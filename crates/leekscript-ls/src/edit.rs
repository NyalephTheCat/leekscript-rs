//! Editing extras: include paths kept up to date when files are renamed or moved, linked
//! editing of a local's occurrences, and range formatting.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use leekscript_syntax::ast::StmtKind;
use leekscript_syntax::lexer::lex;
use leekscript_syntax::token::{Keyword, TokenKind};
use lsp_types::{FileRename, LinkedEditingRanges, Position, Range, TextEdit, Uri, WorkspaceEdit};

use crate::index::Sym;
use crate::lines::LineMap;
use crate::uri::{path_to_uri, uri_to_path};
use crate::workspace::{Workspace, is_source, resolve_include};

/// Where a path goes after the renames (`None`: it does not move).
fn moved(renames: &[(PathBuf, PathBuf)], p: &Path) -> Option<PathBuf> {
    renames.iter().find_map(|(old, new)| {
        if p == old {
            Some(new.clone())
        } else {
            p.strip_prefix(old).ok().map(|rest| new.join(rest))
        }
    })
}

/// `workspace/willRenameFiles`: the include paths that name a renamed or moved file (or a file
/// of a renamed folder), and those of the moved files themselves, rewritten.
#[allow(clippy::mutable_key_type)] // `Uri` keys: hashed by their text.
pub fn will_rename(ws: &mut Workspace, files: &[FileRename]) -> Option<WorkspaceEdit> {
    let renames: Vec<(PathBuf, PathBuf)> = files
        .iter()
        .filter_map(|f| {
            let old = uri_to_path(&f.old_uri.parse::<Uri>().ok()?)?;
            let new = uri_to_path(&f.new_uri.parse::<Uri>().ok()?)?;
            Some((old, new))
        })
        .collect();
    if renames.is_empty() {
        return None;
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    for (old, _) in &renames {
        let r = ws.project_of(old).root;
        if !roots.contains(&r) {
            roots.push(r);
        }
    }
    let mut changes: HashMap<Uri, Vec<TextEdit>> = HashMap::new();
    for root in roots {
        for file in ws.project_files(&root) {
            if !is_source(&file) {
                continue;
            }
            let Some(text) = ws.read(&file) else { continue };
            let lines = LineMap::new(&text);
            let new_file = moved(&renames, &file);
            let lexed = lex(&text, leekscript_syntax::Version::V4);
            let mut edits = Vec::new();
            for w in lexed.tokens.windows(3) {
                if w[0].kind != TokenKind::Keyword(Keyword::Include)
                    || w[1].kind != TokenKind::LParen
                    || w[2].kind != TokenKind::Str
                    || w[2].text.len() < 2
                {
                    continue;
                }
                let raw = &w[2].text[1..w[2].text.len() - 1];
                let Some(target) = resolve_include(&root, &file, raw) else {
                    continue;
                };
                let new_target = moved(&renames, &target);
                if new_file.is_none() && new_target.is_none() {
                    continue;
                }
                let from = new_file.clone().unwrap_or_else(|| file.clone());
                let to = new_target.unwrap_or(target.clone());
                let mut path = if raw.starts_with('/') {
                    format!(
                        "/{}",
                        to.strip_prefix(&root)
                            .unwrap_or(&to)
                            .to_string_lossy()
                            .replace('\\', "/")
                    )
                } else {
                    crate::actions::include_path(&root, &from, &to)
                };
                // Written without its extension: keep it so.
                if let Some(ext) = target.extension().and_then(|e| e.to_str())
                    && !raw.ends_with(&format!(".{ext}"))
                    && let Some(stem) = path.strip_suffix(&format!(".{ext}"))
                {
                    path = stem.to_string();
                }
                if path != raw {
                    let s = w[2].span.start as usize + 1;
                    let e = w[2].span.end as usize - 1;
                    edits.push(TextEdit {
                        range: lines.range(&text, s, e),
                        new_text: path,
                    });
                }
            }
            if !edits.is_empty() {
                changes.insert(path_to_uri(&file), edits);
            }
        }
    }
    (!changes.is_empty()).then(|| WorkspaceEdit {
        changes: Some(changes),
        ..Default::default()
    })
}

/// `textDocument/linkedEditingRange`: the occurrences of a local variable or parameter in the
/// file, edited together.
pub fn linked_editing(
    ws: &mut Workspace,
    path: &Path,
    pos: Position,
) -> Option<LinkedEditingRanges> {
    let (e, fi) = ws.programs_of(path).into_iter().next()?;
    let p = &e.prog;
    let f = &p.files[fi];
    let at = p.global_offset(fi, f.lines.offset(&f.text, pos));
    let o = p.index.occ_at(at)?;
    if !matches!(o.sym, Sym::Local(_)) {
        return None;
    }
    let ranges: Vec<Range> = p
        .index
        .refs(&o.sym)
        .filter(|r| p.locate(r.span.start as usize).0 == fi)
        .map(|r| p.span_range(r.span).1)
        .collect();
    (ranges.len() > 1).then_some(LinkedEditingRanges {
        ranges,
        word_pattern: Some("[A-Za-z_À-ÖØ-öø-ÿ][A-Za-z0-9_À-ÖØ-öø-ÿ]*".into()),
    })
}

/// The ranges of the units range formatting works on: top-level statements, and the members
/// of the classes the range is inside of.
fn units(
    program: &leekscript_syntax::Program,
    range: Option<(usize, usize)>,
) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for st in &program.statements {
        let (s, e) = (st.span.start as usize, st.span.end as usize);
        if let (StmtKind::Class(c), Some((rs, re))) = (&st.kind, range)
            && s < rs
            && re < e
        {
            out.extend(
                c.members
                    .iter()
                    .map(|m| (m.span.start as usize, m.span.end as usize)),
            );
            continue;
        }
        out.push((s, e));
    }
    out
}

/// Extends a range to the start of its line when only blanks precede it there.
fn from_line_start(text: &str, s: usize) -> usize {
    let ls = text[..s].rfind('\n').map_or(0, |i| i + 1);
    if text[ls..s].trim().is_empty() { ls } else { s }
}

/// `textDocument/rangeFormatting`: the statements (or class members) the range touches,
/// replaced by their formatted text.
pub fn format_range(
    ws: &mut Workspace,
    path: &Path,
    range: Range,
) -> Result<Vec<TextEdit>, String> {
    let text = ws.read(path).ok_or("file not found")?;
    let full = crate::features::format(ws, path)?;
    let Some(out) = full.into_iter().next().map(|e| e.new_text) else {
        return Ok(Vec::new());
    };
    let lines = LineMap::new(&text);
    let (rs, re) = (
        lines.offset(&text, range.start),
        lines.offset(&text, range.end),
    );
    let project = ws.project_of(path);
    let version = project
        .config
        .language_version()
        .unwrap_or(ws.settings.version);
    let classes: Vec<String> = ws
        .project_files(&project.root)
        .iter()
        .filter_map(|f| ws.read(f))
        .flat_map(|t| leekscript_fmt::declared_classes(&t, version))
        .collect();
    let classes: Vec<&str> = classes.iter().map(String::as_str).collect();
    let options = leekscript_syntax::ParseOptions {
        version,
        strict: false,
        allow_unreleased: true,
    };
    let a = leekscript_syntax::parse_with_classes(&text, &options, &classes);
    let b = leekscript_syntax::parse_with_classes(&out, &options, &classes);
    let ua = units(&a.program, Some((rs, re)));
    // The same units in the formatted text: the formatter keeps the tree.
    let inside = a.program.statements.iter().position(|st| {
        matches!(st.kind, StmtKind::Class(_))
            && (st.span.start as usize) < rs
            && re < st.span.end as usize
    });
    let ub = match inside {
        Some(k) => match &b.program.statements.get(k).map(|s| &s.kind) {
            Some(StmtKind::Class(c)) => {
                let mut v = units(&b.program, None);
                v.splice(
                    k..=k,
                    c.members
                        .iter()
                        .map(|m| (m.span.start as usize, m.span.end as usize)),
                );
                v
            }
            _ => return Ok(Vec::new()),
        },
        None => units(&b.program, None),
    };
    if ua.len() != ub.len() {
        return Ok(Vec::new());
    }
    let mut edits = Vec::new();
    for (&(s, e), &(s2, e2)) in ua.iter().zip(&ub) {
        if e < rs || s > re.max(rs + 1) {
            continue;
        }
        let (s, s2) = (from_line_start(&text, s), from_line_start(&out, s2));
        if text[s..e] == out[s2..e2] {
            continue;
        }
        edits.push(TextEdit {
            range: lines.range(&text, s, e),
            new_text: out[s2..e2].to_string(),
        });
    }
    Ok(edits)
}
