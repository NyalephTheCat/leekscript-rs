//! The language features, on top of the [`Workspace`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use leekscript_analysis::{ClassId, Type, VarKind};
use leekscript_runtime::stdlib::{FUNCTIONS, Lookup, lookup};
use leekscript_syntax::ast::{MemberKind, StmtKind};
use leekscript_syntax::{Severity, resolve_relative};
use lsp_types as lsp;
use lsp_types::{
    CompletionItem, CompletionItemKind, DocumentSymbol, Hover, HoverContents, InsertTextFormat,
    Location, MarkupContent, MarkupKind, ParameterInformation, ParameterLabel, Position, Range,
    SemanticToken, SemanticTokenModifier, SemanticTokenType, SignatureHelp, SignatureInformation,
    SymbolKind, TextEdit, Uri,
};

use crate::docs::{self, Signature};
use crate::doxygen::Doc;
use crate::gamedata::GameData;
use crate::index::{Sym, class_of_type};
use crate::program::Analysed;
use crate::uri::path_to_uri;
use crate::workspace::{Entry, Workspace};

/// Semantic token types, in legend order.
pub const TOKEN_TYPES: [SemanticTokenType; 12] = [
    SemanticTokenType::FUNCTION,
    SemanticTokenType::METHOD,
    SemanticTokenType::CLASS,
    SemanticTokenType::VARIABLE,
    SemanticTokenType::PARAMETER,
    SemanticTokenType::PROPERTY,
    SemanticTokenType::TYPE,
    SemanticTokenType::KEYWORD,
    SemanticTokenType::STRING,
    SemanticTokenType::NUMBER,
    SemanticTokenType::COMMENT,
    SemanticTokenType::OPERATOR,
];

/// Semantic token modifiers, in legend order (bit `i` is modifier `i`).
pub const TOKEN_MODIFIERS: [SemanticTokenModifier; 6] = [
    SemanticTokenModifier::DECLARATION,
    SemanticTokenModifier::READONLY,
    SemanticTokenModifier::STATIC,
    SemanticTokenModifier::DEFAULT_LIBRARY,
    SemanticTokenModifier::DEPRECATED,
    SemanticTokenModifier::DOCUMENTATION,
];

/// Modifier bit of [`SemanticTokenModifier::DOCUMENTATION`].
const DOC_MOD: u32 = 1 << 5;

/// lsx's own keywords and build-time names, offered in lsx files.
const LSX_KEYWORDS: &[&str] = &[
    "import",
    "export",
    "from",
    "enum",
    "interface",
    "implements",
    "get",
    "set",
    "unroll",
];

/// Keywords offered by completion, with the first version where they exist.
const KEYWORDS: &[(&str, u32)] = &[
    ("var", 1),
    ("global", 1),
    ("function", 1),
    ("return", 1),
    ("if", 1),
    ("else", 1),
    ("while", 1),
    ("for", 1),
    ("in", 1),
    ("do", 1),
    ("break", 1),
    ("continue", 1),
    ("true", 1),
    ("false", 1),
    ("null", 1),
    ("not", 1),
    ("and", 1),
    ("or", 1),
    ("xor", 1),
    ("include", 1),
    ("class", 2),
    ("extends", 2),
    ("new", 2),
    ("this", 2),
    ("super", 2),
    ("static", 2),
    ("public", 2),
    ("private", 2),
    ("protected", 2),
    ("constructor", 2),
    ("instanceof", 2),
    ("final", 3),
    ("switch", 3),
    ("case", 3),
    ("default", 3),
    ("as", 4),
    ("integer", 4),
    ("real", 4),
    ("boolean", 4),
    ("string", 4),
    ("any", 4),
    ("void", 4),
    ("big_integer", 4),
    ("match", 5),
];

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// A position in a file of an entry.
fn global_offset(e: &Entry, file: usize, pos: Position) -> usize {
    let f = &e.prog.files[file];
    e.prog.global_offset(file, f.lines.offset(&f.text, pos))
}

fn location(p: &Analysed, span: leekscript_syntax::Span) -> Location {
    let (file, range) = p.span_range(span);
    Location::new(path_to_uri(&p.files[file].path), range)
}

/// Converts the diagnostics of every program containing one of `roots`' files, by file.
pub fn diagnostics(ws: &Workspace, roots: &[PathBuf]) -> Vec<(PathBuf, Vec<lsp::Diagnostic>)> {
    let mut files: Vec<PathBuf> = Vec::new();
    for r in roots {
        if let Some(e) = ws.programs.get(r) {
            for f in &e.prog.files {
                if !files.contains(&f.path) {
                    files.push(f.path.clone());
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut lints_by: HashMap<PathBuf, Vec<crate::lints::Lint>> = HashMap::new();
    for path in files {
        let mut seen = HashSet::new();
        let mut diags = Vec::new();
        let entries = ws.entries_of(&path);
        for &(e, fi) in &entries {
            let p = &e.prog;
            for d in p.diagnostics.iter().filter(|d| d.file == fi) {
                let f = &p.files[fi];
                let mut end = d.end;
                if end == d.start {
                    end = f.text[d.start..]
                        .chars()
                        .next()
                        .filter(|c| *c != '\n')
                        .map_or(d.start, |c| d.start + c.len_utf8());
                }
                let range = f.lines.range(&f.text, d.start, end);
                let code = if d.message.is_some() {
                    "LSX"
                } else {
                    d.diagnostic.code.name()
                };
                let key = (
                    range.start.line,
                    range.start.character,
                    range.end.line,
                    range.end.character,
                    code,
                );
                if !seen.insert(key) {
                    continue;
                }
                diags.push(lsp::Diagnostic {
                    range,
                    severity: Some(match d.diagnostic.severity {
                        Severity::Error => lsp::DiagnosticSeverity::ERROR,
                        Severity::Warning => lsp::DiagnosticSeverity::WARNING,
                    }),
                    code: Some(lsp::NumberOrString::String(code.to_string())),
                    source: Some(
                        if d.message.is_some() {
                            "lsx"
                        } else {
                            "leekscript"
                        }
                        .into(),
                    ),
                    message: d.message.clone().unwrap_or_else(|| message(&d.diagnostic)),
                    ..Default::default()
                });
            }
        }
        // lsx: the last build's warnings, while the file is as it was built.
        if let Some(&(e, fi)) = entries.first() {
            let text = &e.prog.files[fi].text;
            for w in ws
                .builds
                .iter()
                .flat_map(|b| &b.warnings)
                .filter(|w| w.path == path && &w.text == text)
            {
                let f = &e.prog.files[fi];
                diags.push(lsp::Diagnostic {
                    range: f.lines.range(&f.text, w.start, w.end),
                    severity: Some(lsp::DiagnosticSeverity::WARNING),
                    code: Some(lsp::NumberOrString::String(
                        crate::lsxview::JAVA_METHOD_SIZE.into(),
                    )),
                    source: Some("lsx".into()),
                    message: w.message.clone(),
                    ..Default::default()
                });
            }
        }
        // The editor's own diagnostics: unused things only when every program containing
        // the file reports them.
        if ws.settings.extra_diagnostics {
            let owners: Vec<(&PathBuf, &Entry, usize)> = entries
                .iter()
                .map(|&(e, fi)| (&e.prog.root, e, fi))
                .collect();
            let mut per: Vec<Vec<crate::lints::Lint>> = Vec::new();
            for (root, e, fi) in &owners {
                let all = lints_by
                    .entry((*root).clone())
                    .or_insert_with(|| crate::lints::lints(e));
                per.push(all.iter().filter(|l| l.file == *fi).cloned().collect());
            }
            if let Some((_, e, fi)) = owners.first() {
                let f = &e.prog.files[*fi];
                let same = |a: &crate::lints::Lint, b: &crate::lints::Lint| {
                    a.code == b.code && a.start == b.start && a.end == b.end
                };
                let mut shown: Vec<&crate::lints::Lint> = Vec::new();
                for l in per.iter().flatten() {
                    let keep = if l.all_programs {
                        per.iter().all(|o| o.iter().any(|m| same(m, l)))
                    } else {
                        true
                    };
                    if keep && !shown.iter().any(|m| same(m, l)) {
                        shown.push(l);
                    }
                }
                for l in shown {
                    diags.push(lsp::Diagnostic {
                        range: f.lines.range(&f.text, l.start, l.end),
                        severity: Some(l.severity),
                        code: Some(lsp::NumberOrString::String(l.code.into())),
                        source: Some("leekscript".into()),
                        message: l.message.clone(),
                        tags: l.unnecessary.then(|| vec![lsp::DiagnosticTag::UNNECESSARY]),
                        ..Default::default()
                    });
                }
            }
        }
        out.push((path, diags));
    }
    out
}

/// The message of an official error code given by its number (the reference's ordinal), with
/// its parameters, when the code is known.
pub fn describe_ordinal(n: u64, params: &[String]) -> Option<String> {
    let code = leekscript_syntax::ErrorCode::ALL
        .iter()
        .copied()
        .find(|c| c.ordinal().map(u64::from) == Some(n))?;
    Some(words(code.name(), params))
}

fn words(name: &str, params: &[String]) -> String {
    let mut words = name.to_lowercase().replace('_', " ");
    if let Some(first) = words.get(0..1) {
        words = first.to_uppercase() + &words[1..];
    }
    if params.is_empty() {
        words
    } else {
        format!("{words}: {}", params.join(", "))
    }
}

/// A readable message: the code in words, then its parameters.
pub fn message(d: &leekscript_syntax::Diagnostic) -> String {
    words(d.code.name(), &d.params)
}

/// `textDocument/hover`.
pub fn hover(ws: &mut Workspace, path: &Path, pos: Position) -> Option<Hover> {
    let game = ws.game_data();
    for (e, fi) in ws.programs_of(path) {
        let g = global_offset(e, fi, pos);
        let Some(o) = e.prog.index.occ_at(g) else {
            if let Some(h) = game.as_deref().and_then(|gd| id_hover(e, fi, pos, gd)) {
                return Some(h);
            }
            continue;
        };
        let mut text = docs::hover(&e.prog, e.manifest.as_deref(), &o.sym, o.ty.as_ref())?;
        if e.prog.lsx {
            text = lsx_names(text, o.sym.name(&e.prog.analysis), e.prog.text_of(o.span));
            // What the build makes of the declaration.
            let notes: Vec<&str> = e
                .prog
                .index
                .decls(&o.sym)
                .filter_map(|d| e.prog.notes.iter().find(|(s, _)| *s == d.span))
                .map(|(_, n)| n.as_str())
                .collect();
            if let Some(n) = notes.first() {
                text = after_code(text, n);
            }
        }
        // Game constants: what they stand for.
        if let (Sym::Constant(name), Some(gd)) = (&o.sym, game.as_deref())
            && let Some(d) = gd.constant_doc(name)
        {
            text.push_str("\n\n---\n\n");
            text.push_str(&d);
        }
        return Some(Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: text,
            }),
            range: Some(e.prog.span_range(o.span).1),
        });
    }
    None
}

/// lsx: a hover written with the generated code's name of a symbol (`get_x`, `grid_cells`)
/// shows the source's (`x`, `cells`), and says what it is.
fn lsx_names(text: String, name: &str, source: &str) -> String {
    if name == source || source.is_empty() {
        return text;
    }
    let what = if name.starts_with("get_") {
        "property getter"
    } else if name.starts_with("set_") {
        "property setter"
    } else {
        "named"
    };
    // Only whole words: `get_x` but not `get_xy`.
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(i) = rest.find(name) {
        let before = rest[..i].chars().next_back();
        let after = rest[i + name.len()..].chars().next();
        out.push_str(&rest[..i]);
        if before.is_some_and(is_ident_char) || after.is_some_and(is_ident_char) {
            out.push_str(name);
        } else {
            out.push_str(source);
        }
        rest = &rest[i + name.len()..];
    }
    out.push_str(rest);
    // After the code block: what the generated code calls it.
    after_code(out, &format!("lsx: {what} `{name}` in the generated code"))
}

/// A hover's text with a paragraph after its first code block.
fn after_code(mut text: String, paragraph: &str) -> String {
    let fence = "```leekscript\n";
    let end = text.find(fence).and_then(|i| {
        text[i + fence.len()..]
            .find("\n```")
            .map(|j| i + fence.len() + j + 4)
    });
    match end {
        Some(end) => text.insert_str(end, &format!("\n\n{paragraph}")),
        None => text.push_str(&format!("\n\n{paragraph}")),
    }
    text
}
/// Hover on a number given to a host function's `weapon` / `chip` / `item` parameter: the
/// item it stands for.
fn id_hover(e: &Entry, fi: usize, pos: Position, gd: &GameData) -> Option<Hover> {
    let f = &e.prog.files[fi];
    let text = &f.text;
    let at = f.lines.offset(text, pos).min(text.len());
    let b = text.as_bytes();
    let mut s = at;
    while s > 0 && b[s - 1].is_ascii_digit() {
        s -= 1;
    }
    let mut end = at;
    while end < b.len() && b[end].is_ascii_digit() {
        end += 1;
    }
    if s == end
        || (s > 0 && (is_ident_char(b[s - 1] as char) || b[s - 1] == b'.'))
        || (end < b.len() && (is_ident_char(b[end] as char) || b[end] == b'.'))
    {
        return None;
    }
    let id: i64 = text[s..end].parse().ok()?;
    let (open, commas) = open_call(&text[..s])?;
    let head = text[..open].trim_end();
    let name_start = head
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_ident_char(*c))
        .last()
        .map(|(i, _)| i)?;
    if head[..name_start].trim_end().ends_with('.') {
        return None;
    }
    let name = &head[name_start..];
    let m = e.manifest.as_deref()?;
    let param = &m
        .functions
        .iter()
        .find(|h| h.name == name)?
        .params
        .get(commas)?
        .name;
    let doc = gd.id_doc(param, id)?;
    Some(Hover {
        contents: HoverContents::Markup(MarkupContent {
            kind: MarkupKind::Markdown,
            value: doc,
        }),
        range: Some(f.lines.range(text, s, end)),
    })
}

/// `textDocument/definition`.
pub fn definition(ws: &mut Workspace, path: &Path, pos: Position) -> Vec<Location> {
    for (e, fi) in ws.programs_of(path) {
        let g = global_offset(e, fi, pos);
        // lsx: a variant built into an array, an `@inline` function expanded.
        let linked: Vec<Location> = e
            .prog
            .links
            .iter()
            .filter(|(u, _)| u.start as usize <= g && g <= u.end as usize)
            .map(|(_, d)| location(&e.prog, *d))
            .collect();
        if !linked.is_empty() {
            return linked;
        }
        if let Some(o) = e.prog.index.occ_at(g) {
            let locs: Vec<Location> = e
                .prog
                .index
                .decls(&o.sym)
                .map(|d| location(&e.prog, d.span))
                .collect();
            if !locs.is_empty() {
                return locs;
            }
        }
    }
    Vec::new()
}

/// Every occurrence of the user symbol at a position, over every program containing the file.
fn occurrences(ws: &mut Workspace, path: &Path, pos: Position, decl: bool) -> Vec<Location> {
    let mut out: Vec<Location> = Vec::new();
    for (e, fi) in ws.programs_of(path) {
        let g = global_offset(e, fi, pos);
        let Some(o) = e.prog.index.occ_at(g) else {
            continue;
        };
        if !o.sym.is_user() {
            continue;
        }
        for r in e.prog.index.refs(&o.sym) {
            if !decl && r.decl {
                continue;
            }
            let l = location(&e.prog, r.span);
            if !out.contains(&l) {
                out.push(l);
            }
        }
    }
    out
}

/// `textDocument/references`.
pub fn references(ws: &mut Workspace, path: &Path, pos: Position, decl: bool) -> Vec<Location> {
    occurrences(ws, path, pos, decl)
}

/// `textDocument/prepareRename`: the range of a renamable name.
pub fn prepare_rename(ws: &mut Workspace, path: &Path, pos: Position) -> Option<Range> {
    for (e, fi) in ws.programs_of(path) {
        let g = global_offset(e, fi, pos);
        if let Some(o) = e.prog.index.occ_at(g) {
            return o.sym.is_user().then(|| e.prog.span_range(o.span).1);
        }
    }
    None
}

/// Whether `name` is a valid new name.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_alphabetic() || first == '_' || first == '$')
        && chars.all(is_ident_char)
        && !KEYWORDS.iter().any(|(k, _)| *k == name)
        && !leekscript_syntax::token::is_reserved_word(name)
}

/// `textDocument/rename`.
#[allow(clippy::mutable_key_type)] // `Uri` caches parsed parts; its hash uses the text only.
pub fn rename(
    ws: &mut Workspace,
    path: &Path,
    pos: Position,
    new_name: &str,
) -> Result<lsp::WorkspaceEdit, String> {
    if !valid_name(new_name) {
        return Err(format!("`{new_name}` is not a valid name"));
    }
    if prepare_rename(ws, path, pos).is_none() {
        return Err("only names declared in the program can be renamed".into());
    }
    let mut changes: HashMap<Uri, Vec<TextEdit>> = HashMap::new();
    for l in occurrences(ws, path, pos, true) {
        changes.entry(l.uri).or_default().push(TextEdit {
            range: l.range,
            new_text: new_name.to_string(),
        });
    }
    Ok(lsp::WorkspaceEdit {
        changes: Some(changes),
        ..Default::default()
    })
}

/// `textDocument/formatting`: one edit replacing the whole text, or none.
pub fn format(ws: &mut Workspace, path: &Path) -> Result<Vec<TextEdit>, String> {
    let text = ws.read(path).ok_or("file not found")?;
    let project = ws.project_of(path);
    let mut config = project.config.format.clone();
    config.version = project
        .config
        .language_version()
        .unwrap_or(ws.settings.version);
    config.lsx = crate::program::is_lsx(path);
    // Classes declared by the other files of the project are types in this one.
    let classes: Vec<String> = ws
        .project_files(&project.root)
        .iter()
        .filter(|f| f.as_path() != path)
        .flat_map(|f| {
            ws.graph
                .outline(f, &ws.docs, config.version)
                .classes
                .clone()
        })
        .collect();
    let classes: Vec<&str> = classes.iter().map(String::as_str).collect();
    let out =
        leekscript_fmt::format_with_classes(&text, &config, &classes).map_err(|e| e.to_string())?;
    if out == text {
        return Ok(Vec::new());
    }
    let lines = crate::lines::LineMap::new(&text);
    Ok(vec![TextEdit {
        range: lines.range(&text, 0, text.len()),
        new_text: out,
    }])
}

fn markdown(value: String) -> lsp::Documentation {
    lsp::Documentation::MarkupContent(MarkupContent {
        kind: MarkupKind::Markdown,
        value,
    })
}

/// A signature with its documentation comment: the summary for the function, the `@param`
/// paragraph for each parameter.
fn sig_info(p: &Analysed, s: &Signature, active: usize) -> SignatureInformation {
    let doc = s.func.and_then(|f| {
        p.index.func_doc(f).cloned().or_else(|| {
            // A method without a comment: that of the method it overrides.
            let a = &p.analysis;
            let class = match a.funcs[f].kind {
                leekscript_analysis::FuncKind::Method(c)
                | leekscript_analysis::FuncKind::StaticMethod(c) => c,
                _ => return None,
            };
            docs::sym_doc(p, &Sym::Member(class, s.name.clone()))
        })
    });
    let link = docs::linker(p);
    SignatureInformation {
        label: s.label(),
        documentation: doc
            .as_ref()
            .map(|d| d.summary_markdown(&link))
            .filter(|t| !t.is_empty())
            .map(markdown),
        parameters: Some(
            s.params
                .iter()
                .enumerate()
                .map(|(i, label)| ParameterInformation {
                    label: ParameterLabel::Simple(label.clone()),
                    documentation: doc
                        .as_ref()
                        .zip(s.names.get(i))
                        .and_then(|(d, n)| d.param(n))
                        .filter(|pd| !pd.text.is_empty())
                        .map(|pd| markdown(crate::doxygen::inline(&pd.text, &link))),
                })
                .collect(),
        ),
        active_parameter: Some(active as u32),
    }
}

/// A completion item with the brief description of a documentation comment.
fn with_doc(mut it: CompletionItem, p: &Analysed, doc: Option<Doc>) -> CompletionItem {
    if let Some(d) = doc
        && !d.brief.is_empty()
    {
        it.documentation = Some(markdown(d.brief_markdown(&docs::linker(p))));
    }
    it
}

/// The class and static-ness of a receiver written before a `.` ending at `dot` (a file
/// offset), or the name of a built-in class / type for v5 methods.
enum Receiver {
    Class(ClassId, bool),
    Builtin(&'static str, bool),
}

fn builtin_of(t: &Type) -> Option<&'static str> {
    Some(match t.without_null() {
        Type::Array(_) => "Array",
        Type::Map(..) => "Map",
        Type::Set(_) => "Set",
        Type::Interval(_) => "Interval",
        Type::Str => "String",
        Type::Int | Type::Real | Type::Big => "Math",
        _ => return None,
    })
}

fn receiver(e: &Entry, fi: usize, text: &str, dot: usize) -> Option<Receiver> {
    let p = &e.prog;
    let before = &text[..dot];
    let trimmed = before.trim_end();
    let start = trimmed
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_ident_char(*c))
        .last()
        .map(|(i, _)| i)?;
    let word = &trimmed[start..];
    let analysed = &p.files[fi].text;
    // Positions are only meaningful in the analysed text up to where it equals the current one.
    let same = analysed.get(..trimmed.len()) == Some(trimmed);
    let g = p.global_offset(fi, start.min(analysed.len()));
    if word == "this" {
        return p.index.class_at(g).map(|c| Receiver::Class(c, false));
    }
    if same
        && let Some(o) = p.index.occ_at(g)
        && o.span.start as usize == g
    {
        match &o.sym {
            Sym::Class(c) => return Some(Receiver::Class(*c, true)),
            Sym::BuiltinClass(n) => {
                let n = if n == "Number" { "Math" } else { n.as_str() };
                return FUNCTIONS
                    .iter()
                    .find_map(|d| (d.class == Some(n)).then(|| d.class.unwrap_or("")))
                    .map(|c| Receiver::Builtin(c, true));
            }
            Sym::Local(v) => {
                if let Some(t) =
                    o.ty.as_ref()
                        .filter(|t| !t.is_any())
                        .or(p.index.var_types.get(v))
                {
                    return receiver_of_type(t);
                }
            }
            Sym::Global(gl) => {
                if let Some(t) =
                    o.ty.as_ref()
                        .filter(|t| !t.is_any())
                        .or(p.index.global_types.get(gl))
                {
                    return receiver_of_type(t);
                }
            }
            _ => {
                if let Some(t) = &o.ty {
                    return receiver_of_type(t);
                }
            }
        }
    }
    // Stale index (the text changed): by name.
    if let Some(&c) = p.analysis.class_names.get(word) {
        return Some(Receiver::Class(c, true));
    }
    let local = p
        .index
        .locals_at(g)
        .into_iter()
        .rev()
        .find(|l| l.name == word)
        .and_then(|l| p.index.var_types.get(&l.var));
    if let Some(t) = local {
        return receiver_of_type(t);
    }
    let class = if word == "Number" { "Math" } else { word };
    FUNCTIONS
        .iter()
        .find_map(|d| d.class.filter(|c| *c == class))
        .map(|c| Receiver::Builtin(c, true))
}

fn receiver_of_type(t: &Type) -> Option<Receiver> {
    if let Some((c, st)) = class_of_type(t) {
        return Some(Receiver::Class(c, st));
    }
    builtin_of(t).map(|b| Receiver::Builtin(b, false))
}

/// `textDocument/signatureHelp`, found textually (the call may not parse yet).
pub fn signature_help(ws: &mut Workspace, path: &Path, pos: Position) -> Option<SignatureHelp> {
    let current = ws.read(path);
    let (e, fi) = ws.completion_program(path)?;
    let text = current.unwrap_or_else(|| e.prog.files[fi].text.clone());
    let lines = crate::lines::LineMap::new(&text);
    let cursor = lines.offset(&text, pos);
    let (open, commas) = open_call(&text[..cursor])?;
    let head = text[..open].trim_end();
    let name_start = head
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_ident_char(*c))
        .last()
        .map(|(i, _)| i)?;
    let name = &head[name_start..];
    let before = head[..name_start].trim_end();
    let p = &e.prog;
    let v = p.version.number() as u8;
    let manifest = e.manifest.as_deref();
    let mut sigs: Vec<Signature> = Vec::new();
    if let Some(dot_rel) = before.strip_suffix('.').map(str::len) {
        match receiver(e, fi, &text, dot_rel) {
            Some(Receiver::Class(c, _)) => {
                if let Some(decl) = crate::index::member_class(&p.analysis, c, name) {
                    sigs = docs::signatures(p, manifest, &Sym::Member(decl, name.to_string()));
                }
            }
            Some(Receiver::Builtin(class, is_static)) => {
                if let Some(d) = FUNCTIONS
                    .iter()
                    .find(|d| d.class == Some(class) && d.method_name() == name)
                {
                    sigs = docs::stdlib_signatures(d);
                    for s in &mut sigs {
                        s.name = name.to_string();
                        if !is_static && !s.params.is_empty() {
                            s.params.remove(0);
                            s.names.remove(0);
                            s.min = s.min.saturating_sub(1);
                        }
                    }
                }
            }
            None => {}
        }
    } else {
        let g = p.global_offset(fi, name_start.min(p.files[fi].text.len()));
        let sym = match p.index.occ_at(g) {
            Some(o) if p.text_of(o.span) == name => Some(o.sym.clone()),
            _ => None,
        }
        .or_else(|| {
            if p.analysis.class_names.contains_key(name) {
                p.analysis.class_names.get(name).map(|&c| Sym::Class(c))
            } else if p.analysis.function_names.contains_key(name) {
                Some(Sym::Function(name.to_string()))
            } else {
                Some(Sym::System(name.to_string()))
            }
        })?;
        sigs = docs::signatures(p, manifest, &sym);
        let _ = v;
    }
    if sigs.is_empty() {
        return None;
    }
    let active_sig = sigs
        .iter()
        .position(|s| s.params.len() > commas)
        .unwrap_or(0);
    Some(SignatureHelp {
        signatures: sigs.iter().map(|s| sig_info(p, s, commas)).collect(),
        active_signature: Some(active_sig as u32),
        active_parameter: Some(commas as u32),
    })
}

/// The unclosed `(` before the end of `text` and the number of top-level commas after it.
fn open_call(text: &str) -> Option<(usize, usize)> {
    let b = text.as_bytes();
    let mut depth = 0i32;
    let mut commas = 0;
    let mut i = b.len();
    let mut quote: Option<u8> = None;
    while i > 0 {
        i -= 1;
        let c = b[i];
        if let Some(q) = quote {
            if c == q && (i == 0 || b[i - 1] != b'\\') {
                quote = None;
            }
            continue;
        }
        match c {
            b'"' | b'\'' => quote = Some(c),
            b')' | b']' | b'}' => depth += 1,
            b'[' | b'{' => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
            }
            b'(' => {
                if depth == 0 {
                    return Some((i, commas));
                }
                depth -= 1;
            }
            b',' if depth == 0 => commas += 1,
            b';' if depth == 0 => return None,
            _ => {}
        }
    }
    None
}

fn item(label: &str, kind: CompletionItemKind, detail: Option<String>) -> CompletionItem {
    CompletionItem {
        label: label.to_string(),
        kind: Some(kind),
        detail,
        ..Default::default()
    }
}

fn fn_item(s: &Signature, kind: CompletionItemKind, sort: &str) -> CompletionItem {
    CompletionItem {
        label: s.name.clone(),
        kind: Some(kind),
        detail: Some(s.label()),
        insert_text: Some(s.snippet()),
        insert_text_format: Some(InsertTextFormat::SNIPPET),
        sort_text: Some(format!("{sort}{}", s.name)),
        ..Default::default()
    }
}

fn member_items(e: &Entry, c: ClassId, statics: bool, out: &mut Vec<CompletionItem>) {
    let p = &e.prog;
    let a = &p.analysis;
    let mut seen = HashSet::new();
    for k in a.class_chain(c) {
        let class = &a.classes[k];
        let (fields, methods) = if statics {
            (&class.static_fields, &class.static_methods)
        } else {
            (&class.fields, &class.methods)
        };
        for f in fields {
            if seen.insert(f.name.clone()) {
                let t = f.declared.as_ref().map(|t| t.display(a));
                let doc = docs::sym_doc(p, &Sym::Member(k, f.name.clone()));
                out.push(with_doc(
                    item(&f.name, CompletionItemKind::FIELD, t),
                    p,
                    doc,
                ));
            }
        }
        for m in methods {
            // lsx: a property's accessors are its name, read like a field.
            if p.lsx
                && let Some(prop) = m
                    .name
                    .strip_prefix("get_")
                    .or_else(|| m.name.strip_prefix("set_"))
            {
                if seen.insert(prop.to_string()) {
                    let s = docs::user_signature(a, m.func, &m.name);
                    let t = m.name.starts_with("get_").then(|| s.ret.clone());
                    let doc = docs::sym_doc(p, &Sym::Member(k, m.name.clone()));
                    let mut it = item(prop, CompletionItemKind::PROPERTY, t);
                    it.sort_text = Some(format!("0{prop}"));
                    out.push(with_doc(it, p, doc));
                }
                continue;
            }
            if seen.insert(m.name.clone()) {
                let s = docs::user_signature(a, m.func, &m.name);
                let doc = docs::sym_doc(p, &Sym::Member(k, m.name.clone()));
                out.push(with_doc(
                    fn_item(&s, CompletionItemKind::METHOD, "0"),
                    p,
                    doc,
                ));
            }
        }
    }
}

/// lsx: the top-level names a file sees (its declarations, its imports), then what the other
/// modules export, imported on acceptance; and the prelude's names.
fn lsx_items(
    e: &Entry,
    fi: usize,
    m: &crate::lsxmod::Modules,
    text: &str,
    seen: &mut HashSet<String>,
    out: &mut Vec<CompletionItem>,
) {
    let p = &e.prog;
    let a = &p.analysis;
    let f = &p.files[fi];
    let (lo, hi) = (f.start as u32, (f.start + f.text.len()) as u32);
    let sym_of = |name: &str| -> Option<&Sym> {
        p.index
            .occs
            .iter()
            .filter(|o| lo <= o.span.start && o.span.end <= hi)
            .filter(|o| {
                matches!(
                    o.sym,
                    Sym::Function(_) | Sym::Global(_) | Sym::Class(_) | Sym::Define(_)
                )
            })
            .find(|o| p.text_of(o.span) == name)
            .map(|o| &o.sym)
    };
    for name in m.visible() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let it = match sym_of(&name) {
            Some(Sym::Function(n)) => match a.function_names.get(n) {
                Some(&id) => {
                    let mut s = docs::user_signature(a, id, n);
                    s.name = name.clone();
                    let doc = p.index.func_doc(id).cloned();
                    with_doc(fn_item(&s, CompletionItemKind::FUNCTION, "1"), p, doc)
                }
                None => item(&name, CompletionItemKind::FUNCTION, None),
            },
            Some(sym @ Sym::Global(g)) => {
                let t = p.index.global_types.get(g).map(|t| t.display(a));
                let doc = docs::sym_doc(p, sym);
                with_doc(item(&name, CompletionItemKind::VARIABLE, t), p, doc)
            }
            Some(sym @ Sym::Class(_)) => {
                let doc = docs::sym_doc(p, sym);
                with_doc(item(&name, CompletionItemKind::CLASS, None), p, doc)
            }
            Some(Sym::Define(n)) => {
                let value = p
                    .defines
                    .iter()
                    .find(|d| &d.name == n)
                    .map(|d| p.text_of(d.value).to_string());
                item(&name, CompletionItemKind::CONSTANT, value)
            }
            _ => item(&name, CompletionItemKind::VARIABLE, None),
        };
        let mut it = it;
        it.sort_text = Some(format!("1{name}"));
        out.push(it);
    }
    // Not imported yet: imported on acceptance.
    for x in &m.exported {
        if seen.contains(&x.name) {
            continue;
        }
        let mut it = item(
            &x.name,
            symbol_completion_kind(x.kind),
            Some(format!("import from \"{}\"", x.path)),
        );
        it.sort_text = Some(format!("5{}", x.name));
        it.additional_text_edits = Some(vec![m.import_edit(text, &x.path, &x.name)]);
        out.push(it);
    }
    for x in &m.exported {
        seen.insert(x.name.clone());
    }
    // The prelude (`Option`, `Result`), included when named.
    for (name, kind) in [
        ("Option", CompletionItemKind::CLASS),
        ("Result", CompletionItemKind::CLASS),
        ("Some", CompletionItemKind::FUNCTION),
        ("None", CompletionItemKind::CONSTANT),
        ("Ok", CompletionItemKind::FUNCTION),
        ("Err", CompletionItemKind::FUNCTION),
    ] {
        if seen.insert(name.to_string()) {
            let mut it = item(name, kind, Some("lsx prelude".into()));
            it.sort_text = Some(format!("3{name}"));
            out.push(it);
        }
    }
}

/// The completion kind of a declaration's symbol kind.
fn symbol_completion_kind(k: lsp::SymbolKind) -> CompletionItemKind {
    match k {
        lsp::SymbolKind::FUNCTION => CompletionItemKind::FUNCTION,
        lsp::SymbolKind::CLASS => CompletionItemKind::CLASS,
        _ => CompletionItemKind::VARIABLE,
    }
}

/// lsx: inside `import { … } from "m"` (on one line), the names `m` exports that the list
/// does not hold yet.
fn import_list_items(
    ws: &mut Workspace,
    path: &Path,
    m: &crate::lsxmod::Modules,
    text: &str,
    cursor: usize,
) -> Option<Vec<CompletionItem>> {
    let start = text[..cursor].rfind('\n').map_or(0, |i| i + 1);
    let end = text[cursor..].find('\n').map_or(text.len(), |i| cursor + i);
    let (before, after) = (&text[start..cursor], &text[cursor..end]);
    let open = before.trim_start().strip_prefix("import")?.trim_start();
    let listed = open.strip_prefix('{')?;
    if listed.contains('}') {
        return None;
    }
    let close = after.find('}')?;
    let tail = after[close + 1..]
        .trim_start()
        .strip_prefix("from")?
        .trim_start();
    let module = tail.strip_prefix('"')?.split('"').next()?;
    let root = ws.project_of(path).root;
    let file = root.join(format!("{}.lsx", resolve_relative(&m.name, module)));
    let written: Vec<&str> = listed
        .split(',')
        .chain(after[..close].split(','))
        .map(|n| n.split_whitespace().next().unwrap_or(""))
        .collect();
    Some(
        m.exported
            .iter()
            .filter(|x| x.file == file && !written.contains(&x.name.as_str()))
            .map(|x| item(&x.name, symbol_completion_kind(x.kind), None))
            .collect(),
    )
}

/// `textDocument/completion`.
pub fn completion(ws: &mut Workspace, path: &Path, pos: Position) -> Vec<CompletionItem> {
    let game = ws.game_data();
    let text = ws.read(path).unwrap_or_default();
    let lines = crate::lines::LineMap::new(&text);
    let cursor = lines.offset(&text, pos);
    let lsx = crate::program::is_lsx(path).then(|| crate::lsxmod::Modules::of(ws, path));
    // lsx: inside `import { … } from "m"`, what `m` exports.
    if let Some(m) = &lsx
        && let Some(items) = import_list_items(ws, path, m, &text, cursor)
    {
        return items;
    }
    let program = ws.completion_program(path);
    // `/**` above a declaration: its documentation skeleton.
    if let Some(item) = crate::docgen::skeleton(
        program.map(|(e, _)| e),
        program.map(|(_, fi)| fi),
        &text,
        pos,
        cursor,
    ) {
        return vec![item];
    }
    let Some((e, fi)) = program else {
        return Vec::new();
    };
    let prefix_start = text[..cursor]
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_ident_char(*c))
        .last()
        .map_or(cursor, |(i, _)| i);
    let p = &e.prog;
    let v = p.version.number();
    let ftext = &p.files[fi].text;
    // Offsets into the analysed text (it may be an older version of the file).
    let at = cursor.min(ftext.len());
    let g = p.global_offset(fi, at);
    let mut out = Vec::new();
    if text[..prefix_start].ends_with('.') {
        match receiver(e, fi, &text, prefix_start - 1) {
            Some(Receiver::Class(c, statics)) => member_items(e, c, statics, &mut out),
            Some(Receiver::Builtin(class, statics)) if v >= 5 || p.lsx => {
                // (lsx sources have the v5 grammar: `xs.push(x)` is written)
                let v = v.max(5);
                let mut seen = HashSet::new();
                for d in FUNCTIONS.iter().filter(|d| {
                    d.class == Some(class)
                        && d.since <= v as u8
                        && d.until.is_none_or(|(u, _)| v as u8 <= u)
                        && (statics || d.receiver.is_some())
                }) {
                    if !seen.insert(d.method_name()) {
                        continue;
                    }
                    let mut s = docs::stdlib_signatures(d).remove(0);
                    s.name = d.method_name().to_string();
                    if !statics && !s.params.is_empty() {
                        s.params.remove(0);
                        s.names.remove(0);
                        s.min = s.min.saturating_sub(1);
                    }
                    out.push(fn_item(&s, CompletionItemKind::METHOD, "0"));
                }
            }
            _ => {}
        }
        return out;
    }
    let a = &p.analysis;
    let mut seen = HashSet::new();
    for l in p.index.locals_at(g).into_iter().rev() {
        if seen.insert(l.name.clone()) {
            let t = p.index.var_types.get(&l.var).map(|t| t.display(a));
            let mut it = item(&l.name, CompletionItemKind::VARIABLE, t);
            it.sort_text = Some(format!("0{}", l.name));
            out.push(with_doc(it, p, docs::sym_doc(p, &Sym::Local(l.var))));
        }
    }
    if v < 5
        && let Some(c) = p.index.class_at(g)
    {
        member_items(e, c, false, &mut out);
        member_items(e, c, true, &mut out);
    }
    if let Some(m) = &lsx {
        lsx_items(e, fi, m, &text, &mut seen, &mut out);
    }
    for (gid, gl) in a.globals.iter().enumerate().filter(|_| lsx.is_none()) {
        if seen.insert(gl.name.clone()) {
            let t = p.index.global_types.get(&gid).map(|t| t.display(a));
            let mut it = item(&gl.name, CompletionItemKind::VARIABLE, t);
            it.sort_text = Some(format!("1{}", gl.name));
            out.push(with_doc(it, p, docs::sym_doc(p, &Sym::Global(gid))));
        }
    }
    for (name, &f) in a.function_names.iter().filter(|_| lsx.is_none()) {
        if seen.insert(name.clone()) {
            let it = fn_item(
                &docs::user_signature(a, f, name),
                CompletionItemKind::FUNCTION,
                "1",
            );
            let doc = p
                .index
                .func_doc(f)
                .cloned()
                .or_else(|| docs::sym_doc(p, &Sym::Function(name.clone())));
            out.push(with_doc(it, p, doc));
        }
    }
    for (cid, c) in a.classes.iter().enumerate().filter(|_| lsx.is_none()) {
        if seen.insert(c.name.clone()) {
            let mut it = item(&c.name, CompletionItemKind::CLASS, None);
            it.sort_text = Some(format!("1{}", c.name));
            out.push(with_doc(it, p, docs::sym_doc(p, &Sym::Class(cid))));
        }
    }
    if let Some(m) = e.manifest.as_deref() {
        for f in m.functions.iter().filter(|f| f.available_in(v as u8)) {
            if seen.insert(f.name.clone()) {
                let mut it = fn_item(&docs::host_signature(f), CompletionItemKind::FUNCTION, "2");
                if f.deprecated {
                    it.tags = Some(vec![lsp::CompletionItemTag::DEPRECATED]);
                }
                out.push(it);
            }
        }
        for c in m.constants.iter().filter(|c| c.available_in(v as u8)) {
            if seen.insert(c.name.clone()) {
                let value = match &c.value {
                    leekscript_host::ConstValue::Int(i) => i.to_string(),
                    leekscript_host::ConstValue::Real(r) => r.to_string(),
                    leekscript_host::ConstValue::String(s) => format!("{s:?}"),
                };
                let mut it = item(&c.name, CompletionItemKind::CONSTANT, Some(value.clone()));
                it.sort_text = Some(format!("3{}", c.name));
                if let Some(gd) = game.as_deref() {
                    if let Some(t) = gd.tool_of_constant(&c.name) {
                        it.detail = Some(format!("{value} · {}", gd.tool_detail(t)));
                    }
                    it.documentation = gd.constant_doc(&c.name).map(markdown);
                }
                out.push(it);
            }
        }
    }
    for d in FUNCTIONS.iter().filter(|d| !d.is_internal()) {
        if let Lookup::Found(_) = lookup(d.name, v as u8)
            && seen.insert(d.name.to_string())
        {
            let s = docs::stdlib_signatures(d).remove(0);
            out.push(fn_item(&s, CompletionItemKind::FUNCTION, "2"));
        }
    }
    for c in leekscript_analysis::constant_names(v) {
        if seen.insert(c.to_string()) {
            let mut it = item(
                c,
                CompletionItemKind::CONSTANT,
                docs::constant_value(c, v as u8),
            );
            it.sort_text = Some(format!("3{c}"));
            out.push(it);
        }
    }
    // lsx: the v5 keywords and the module ones.
    let (v, extra): (u32, &[&str]) = if lsx.is_some() {
        (5, LSX_KEYWORDS)
    } else {
        (v, &[])
    };
    for k in extra {
        if seen.insert(k.to_string()) {
            let mut it = item(k, CompletionItemKind::KEYWORD, None);
            it.sort_text = Some(format!("4{k}"));
            out.push(it);
        }
    }
    for (k, since) in KEYWORDS {
        if *since <= v && seen.insert(k.to_string()) {
            let mut it = item(k, CompletionItemKind::KEYWORD, None);
            it.sort_text = Some(format!("4{k}"));
            out.push(it);
        }
    }
    out
}

/// `textDocument/documentSymbol`: functions, classes with their members, globals and
/// top-level variables of a file.
#[allow(deprecated)] // `DocumentSymbol::deprecated` must be written.
pub fn document_symbols(ws: &mut Workspace, path: &Path) -> Vec<DocumentSymbol> {
    if crate::program::is_lsx(path) {
        return lsx_document_symbols(ws, path);
    }
    let Some((e, fi)) = ws.programs_of(path).into_iter().next() else {
        return Vec::new();
    };
    let p = &e.prog;
    let a = &p.analysis;
    let sym = |name: &str,
               kind: SymbolKind,
               span: leekscript_syntax::Span,
               sel: leekscript_syntax::Span,
               detail: Option<String>,
               children: Option<Vec<DocumentSymbol>>| DocumentSymbol {
        name: if name.is_empty() {
            "?".into()
        } else {
            name.to_string()
        },
        detail,
        kind,
        tags: None,
        deprecated: None,
        range: p.span_range(span).1,
        selection_range: p.span_range(sel).1,
        children,
    };
    let mut out = Vec::new();
    for s in &p.ast.statements {
        if p.locate(s.span.start as usize).0 != fi {
            continue;
        }
        let inner = match &s.kind {
            StmtKind::Export(leekscript_syntax::ast::ExportDecl::Decl(d)) => &**d,
            _ => s,
        };
        match &inner.kind {
            StmtKind::Function(f) => {
                let detail = a
                    .function_names
                    .get(&f.name.name)
                    .map(|&id| docs::user_signature(a, id, &f.name.name).label());
                out.push(sym(
                    &f.name.name,
                    SymbolKind::FUNCTION,
                    s.span,
                    f.name.span,
                    detail,
                    None,
                ));
            }
            StmtKind::Class(c) => {
                let mut children = Vec::new();
                for m in &c.members {
                    match &m.kind {
                        MemberKind::Field { name, .. } => children.push(sym(
                            &name.name,
                            SymbolKind::FIELD,
                            m.span,
                            name.span,
                            None,
                            None,
                        )),
                        MemberKind::Method { name, .. } => children.push(sym(
                            &name.name,
                            SymbolKind::METHOD,
                            m.span,
                            name.span,
                            None,
                            None,
                        )),
                        MemberKind::Constructor { .. } => children.push(sym(
                            "constructor",
                            SymbolKind::CONSTRUCTOR,
                            m.span,
                            m.span,
                            None,
                            None,
                        )),
                    }
                }
                out.push(sym(
                    &c.name.name,
                    SymbolKind::CLASS,
                    s.span,
                    c.name.span,
                    None,
                    Some(children),
                ));
            }
            StmtKind::Global(g) => {
                for item in &g.items {
                    out.push(sym(
                        &item.name.name,
                        SymbolKind::VARIABLE,
                        item.span,
                        item.name.span,
                        Some("global".into()),
                        None,
                    ));
                }
            }
            StmtKind::Var(v) => {
                for item in &v.items {
                    out.push(sym(
                        &item.name.name,
                        SymbolKind::VARIABLE,
                        item.span,
                        item.name.span,
                        None,
                        None,
                    ));
                }
            }
            _ => {}
        }
    }
    // Selection ranges must lie inside ranges: clamp defensively.
    for d in &mut out {
        fix_ranges(d);
    }
    out
}

/// lsx: the symbols of the file as written (its own parse): functions, classes (value classes,
/// enums with their variants, interfaces) with their fields, properties and methods, globals
/// and `@define` constants; signatures from the program's analysis.
#[allow(deprecated)] // `DocumentSymbol::deprecated` must be written.
fn lsx_document_symbols(ws: &mut Workspace, path: &Path) -> Vec<DocumentSymbol> {
    use leekscript_syntax::ast::{ExportDecl, Stmt};
    let Some(text) = ws.read(path) else {
        return Vec::new();
    };
    let parsed = leekscript_syntax::parse(
        &text,
        &leekscript_syntax::ParseOptions {
            lsx: true,
            ..leekscript_syntax::ParseOptions::new(leekscript_syntax::Version::V5)
        },
    );
    let lines = crate::lines::LineMap::new(&text);
    // The signature of a function from the analysis, when the program has the same text.
    let program = ws
        .programs_of(path)
        .into_iter()
        .next()
        .filter(|(e, fi)| e.prog.files[*fi].text == text);
    let signature = |name: leekscript_syntax::Span| -> Option<String> {
        let (e, fi) = program.as_ref()?;
        let p = &e.prog;
        let at = p.files[*fi].start as u32 + name.start;
        let o = p.index.occs.iter().find(|o| o.decl && o.span.start == at)?;
        let (Sym::Function(n) | Sym::Member(_, n)) = &o.sym else {
            return None;
        };
        let id = *p.analysis.function_names.get(n).or_else(|| match &o.sym {
            Sym::Member(c, _) => p.analysis.classes[*c]
                .methods
                .iter()
                .chain(&p.analysis.classes[*c].static_methods)
                .find(|m| &m.name == n)
                .map(|m| &m.func),
            _ => None,
        })?;
        let mut sig = docs::user_signature(&p.analysis, id, n);
        sig.name = p.text_of(o.span).to_string();
        Some(sig.label())
    };
    let sym = |name: &str,
               kind: SymbolKind,
               span: leekscript_syntax::Span,
               sel: leekscript_syntax::Span,
               detail: Option<String>,
               children: Option<Vec<DocumentSymbol>>| DocumentSymbol {
        name: if name.is_empty() {
            "?".into()
        } else {
            name.to_string()
        },
        detail,
        kind,
        tags: None,
        deprecated: None,
        range: lines.range(&text, span.start as usize, span.end as usize),
        selection_range: lines.range(&text, sel.start as usize, sel.end as usize),
        children,
    };
    let has =
        |a: &[leekscript_syntax::ast::Annotation], n: &str| a.iter().any(|x| x.name.name == n);
    let mut out = Vec::new();
    for s in &parsed.program.statements {
        let inner: &Stmt = match &s.kind {
            StmtKind::Export(ExportDecl::Decl(d)) => d,
            _ => s,
        };
        match &inner.kind {
            StmtKind::Function(f) => out.push(sym(
                &f.name.name,
                SymbolKind::FUNCTION,
                s.span,
                f.name.span,
                signature(f.name.span),
                None,
            )),
            StmtKind::Class(c) => {
                let mut children = Vec::new();
                for k in c.enum_constants.iter().flatten() {
                    children.push(sym(
                        &k.name.name,
                        SymbolKind::ENUM_MEMBER,
                        k.span,
                        k.name.span,
                        None,
                        None,
                    ));
                }
                for m in &c.members {
                    children.push(match &m.kind {
                        MemberKind::Field { name, .. } => {
                            let packed = has(&m.annotations, "packed").then(|| "packed".into());
                            sym(
                                &name.name,
                                SymbolKind::FIELD,
                                m.span,
                                name.span,
                                packed,
                                None,
                            )
                        }
                        MemberKind::Method { name, .. }
                            if has(&m.annotations, "get") || has(&m.annotations, "set") =>
                        {
                            let side = if has(&m.annotations, "get") {
                                "get"
                            } else {
                                "set"
                            };
                            let kind = SymbolKind::PROPERTY;
                            sym(&name.name, kind, m.span, name.span, Some(side.into()), None)
                        }
                        MemberKind::Method { name, .. } => sym(
                            &name.name,
                            SymbolKind::METHOD,
                            m.span,
                            name.span,
                            signature(name.span),
                            None,
                        ),
                        MemberKind::Constructor { .. } => sym(
                            "constructor",
                            SymbolKind::CONSTRUCTOR,
                            m.span,
                            m.span,
                            None,
                            None,
                        ),
                    });
                }
                let (kind, detail) = if c.interface {
                    (SymbolKind::INTERFACE, None)
                } else if c.enum_constants.is_some() {
                    (SymbolKind::ENUM, None)
                } else if has(&c.annotations, "value") {
                    (SymbolKind::STRUCT, Some("@value".to_string()))
                } else if has(&c.annotations, "record") {
                    (SymbolKind::STRUCT, Some("@record".to_string()))
                } else {
                    (SymbolKind::CLASS, None)
                };
                out.push(sym(
                    &c.name.name,
                    kind,
                    s.span,
                    c.name.span,
                    detail,
                    Some(children),
                ));
            }
            StmtKind::Global(g) => {
                let define = has(&g.annotations, "define");
                for item in &g.items {
                    let (kind, detail) = if define {
                        let value = item.init.as_ref().map_or("", |e| {
                            text.get(e.span.start as usize..e.span.end as usize)
                                .unwrap_or("")
                        });
                        (SymbolKind::CONSTANT, Some(format!("@define {value}")))
                    } else {
                        (SymbolKind::VARIABLE, Some("global".into()))
                    };
                    out.push(sym(
                        &item.name.name,
                        kind,
                        item.span,
                        item.name.span,
                        detail,
                        None,
                    ));
                }
            }
            StmtKind::Var(v) => {
                for item in &v.items {
                    out.push(sym(
                        &item.name.name,
                        SymbolKind::VARIABLE,
                        item.span,
                        item.name.span,
                        None,
                        None,
                    ));
                }
            }
            _ => {}
        }
    }
    for d in &mut out {
        fix_ranges(d);
    }
    out
}

#[allow(deprecated)]
fn fix_ranges(d: &mut DocumentSymbol) {
    if d.selection_range.start < d.range.start || d.selection_range.end > d.range.end {
        d.selection_range = d.range;
    }
    for c in d.children.iter_mut().flatten() {
        fix_ranges(c);
    }
}

/// Lexical tokens of a file (keywords, word operators, strings, numbers, comments) as
/// `(start, end, type, modifiers)` with file offsets: editors without a grammar (Neovim)
/// highlight with them. In documentation comments, Doxygen commands are keywords and the
/// names they document parameters, both with the `documentation` modifier.
fn lexical_tokens(
    text: &str,
    version: leekscript_syntax::Version,
) -> Vec<(usize, usize, u32, u32)> {
    use leekscript_syntax::token::TokenKind as K;
    let lexed = leekscript_syntax::lexer::lex(text, version);
    let mut out = Vec::new();
    for t in lexed.tokens.iter().filter(|t| !t.synthetic) {
        let (mut s, e) = (t.span.start as usize, t.span.end as usize);
        let ty = match t.kind {
            K::Keyword(_) => 7,
            K::Str => 8,
            K::Number | K::Infinity | K::Pi => 9,
            K::Operator => {
                // `and` / `or` cover only their last two characters (spec §0.2 rule 2).
                if text.get(s..e) != Some(t.text.as_str()) {
                    while s > 0 && text.as_bytes()[s - 1].is_ascii_alphabetic() {
                        s -= 1;
                    }
                }
                if text
                    .get(s..e)
                    .is_some_and(|w| w.bytes().all(|b| b.is_ascii_alphabetic()))
                {
                    7
                } else {
                    11
                }
            }
            _ => continue,
        };
        out.push((s, e, ty, 0));
    }
    for c in &lexed.comments {
        let (s, e) = (c.span.start as usize, c.span.end as usize);
        let body = &text[s..e];
        if !crate::doxygen::is_doc(body) {
            out.push((s, e, 10, 0));
            continue;
        }
        let mut at = s;
        for (hs, he, command) in crate::doxygen::highlights(body) {
            if s + hs > at {
                out.push((at, s + hs, 10, DOC_MOD));
            }
            out.push((s + hs, s + he, if command { 7 } else { 4 }, DOC_MOD));
            at = s + he;
        }
        if e > at {
            out.push((at, e, 10, DOC_MOD));
        }
    }
    out
}

/// `textDocument/semanticTokens/full`.
pub fn semantic_tokens(ws: &mut Workspace, path: &Path) -> Vec<SemanticToken> {
    let Some((e, fi)) = ws.programs_of(path).into_iter().next() else {
        return Vec::new();
    };
    let p = &e.prog;
    let a = &p.analysis;
    let f = &p.files[fi];
    let end = f.start + f.text.len();
    // (start, end, type, modifiers), file offsets.
    let mut spans: Vec<(usize, usize, u32, u32)> = Vec::new();
    for o in &p.index.occs {
        let (s, t) = (o.span.start as usize, o.span.end as usize);
        if s < f.start || t > end || t <= s {
            continue;
        }
        let (ty, mut mods) = match &o.sym {
            Sym::Local(v) if a.vars[*v].kind == VarKind::Param => (4, 0),
            Sym::Local(_) => (3, 0),
            Sym::Global(_) => (3, 1 << 2),
            Sym::Function(_) => (0, 0),
            Sym::Class(_) => (2, 0),
            Sym::BuiltinClass(_) => (2, 1 << 3),
            Sym::Member(c, n) => {
                let k = &a.classes[*c];
                let method = k
                    .methods
                    .iter()
                    .chain(&k.static_methods)
                    .any(|m| &m.name == n);
                let st = p
                    .index
                    .statics
                    .get(&(*c, n.clone()))
                    .copied()
                    .unwrap_or(false);
                // A `final` field (a class constant when static) is read-only.
                let fin = !method
                    && a.class_chain(*c)
                        .into_iter()
                        .flat_map(|k| {
                            a.classes[k]
                                .fields
                                .iter()
                                .chain(&a.classes[k].static_fields)
                        })
                        .any(|f| &f.name == n && f.is_final);
                (
                    if method { 1 } else { 5 },
                    if st { 1 << 2 } else { 0 } | if fin { 1 << 1 } else { 0 },
                )
            }
            Sym::System(n) => {
                let dep = e
                    .manifest
                    .as_deref()
                    .and_then(|m| m.functions.iter().find(|f| &f.name == n))
                    .is_some_and(|f| f.deprecated);
                (0, (1 << 3) | if dep { 1 << 4 } else { 0 })
            }
            Sym::Constant(_) => (3, (1 << 1) | (1 << 3)),
            Sym::Define(_) => (3, (1 << 1) | (1 << 2)),
        };
        // lsx: a property's accessor is read like a field.
        let ty = match &o.sym {
            Sym::Member(_, n)
                if p.lsx
                    && (n.starts_with("get_") || n.starts_with("set_"))
                    && p.text_of(o.span) != n =>
            {
                5
            }
            _ => ty,
        };
        if o.decl {
            mods |= 1;
        }
        spans.push((s - f.start, t - f.start, ty, mods));
    }
    spans.extend(lexical_tokens(&f.text, p.version));
    spans.sort_by_key(|x| (x.0, x.1));
    let mut out = Vec::new();
    let (mut line, mut col) = (0u32, 0u32);
    let mut last_end = 0usize;
    for (s, t, ty, mods) in spans {
        if s < last_end {
            continue;
        }
        last_end = t;
        let r = f.lines.range(&f.text, s, t);
        // Tokens spanning lines (block comments, strings) are sent line by line.
        for l in r.start.line..=r.end.line {
            let start = if l == r.start.line {
                r.start.character
            } else {
                0
            };
            let stop = if l == r.end.line {
                r.end.character
            } else {
                let next = f.lines.offset(&f.text, lsp::Position::new(l + 1, 0));
                let this = f.lines.offset(&f.text, lsp::Position::new(l, 0));
                let line_text = f.text[this..next].trim_end_matches(['\n', '\r']);
                line_text.encode_utf16().count() as u32
            };
            if stop <= start {
                continue;
            }
            let delta_line = l - line;
            let delta_start = if delta_line == 0 { start - col } else { start };
            out.push(SemanticToken {
                delta_line,
                delta_start,
                length: stop - start,
                token_type: ty,
                token_modifiers_bitset: mods,
            });
            line = l;
            col = start;
        }
    }
    out
}

/// Completion inside the string of an `include("…")`: the folders and LeekScript files of the
/// folder typed so far (relative to the file's folder, or to the project root after a leading
/// `/`). `None` outside such a string.
pub fn include_completion(
    ws: &mut Workspace,
    path: &Path,
    pos: Position,
) -> Option<Vec<CompletionItem>> {
    let text = ws.read(path)?;
    let lines = crate::lines::LineMap::new(&text);
    let cursor = lines.offset(&text, pos).min(text.len());
    let line_start = text[..cursor].rfind('\n').map_or(0, |i| i + 1);
    let before = &text[line_start..cursor];
    let quote = before.rfind(['"', '\''])?;
    let head = before[..quote].trim_end();
    let word = |head: &str, w: &str| {
        head.ends_with(w)
            && !head[..head.len() - w.len()]
                .chars()
                .next_back()
                .is_some_and(is_ident_char)
    };
    // lsx: `import … from "m"` / `export … from "m"`: modules, written without `.lsx`.
    let module = crate::program::is_lsx(path) && word(head, "from");
    if !module
        && !head
            .strip_suffix('(')
            .is_some_and(|h| word(h.trim_end(), "include"))
    {
        return None;
    }
    let typed = &before[quote + 1..];
    let (dir_part, _) = typed.rsplit_once('/').unwrap_or(("", typed));
    let project = ws.project_of(path).root;
    let base = if typed.starts_with('/') {
        project.clone()
    } else {
        path.parent()?.to_path_buf()
    };
    let dir = base.join(dir_part.trim_start_matches('/'));
    let seg_start = cursor - (typed.len() - typed.rfind('/').map_or(0, |i| i + 1));
    let range = lines.range(&text, seg_start, cursor);
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Some(out);
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || p == path {
            continue;
        }
        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
        if !is_dir && !crate::workspace::is_source(&p) {
            continue;
        }
        if module && !is_dir && !crate::program::is_lsx(&p) {
            continue;
        }
        let (label, kind) = if is_dir {
            (format!("{name}/"), CompletionItemKind::FOLDER)
        } else if module {
            (
                name.strip_suffix(".lsx").unwrap_or(&name).to_string(),
                CompletionItemKind::MODULE,
            )
        } else {
            (name, CompletionItemKind::FILE)
        };
        out.push(CompletionItem {
            label: label.clone(),
            kind: Some(kind),
            sort_text: Some(format!("{}{label}", if is_dir { 0 } else { 1 })),
            text_edit: Some(lsp::CompletionTextEdit::Edit(TextEdit {
                range,
                new_text: label,
            })),
            // A folder: offer its contents next.
            command: is_dir.then(|| lsp::Command {
                title: "Suggest".into(),
                command: "editor.action.triggerSuggest".into(),
                arguments: None,
            }),
            ..Default::default()
        });
    }
    out.sort_by(|a, b| a.sort_text.cmp(&b.sort_text));
    Some(out)
}
