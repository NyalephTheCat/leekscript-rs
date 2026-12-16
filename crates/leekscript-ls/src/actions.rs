//! Code actions: quick fixes for diagnostics and refactorings.
//!
//! Quick fixes: insert a missing `;` (`for` headers), remove an unused variable, function or
//! include, rename an unused parameter to `_name`, add the `include` declaring an unknown
//! name, change an unknown name to a close known one, create a missing field or method in its
//! class ([`crate::fixes`]). Refactorings: write the inferred type of a `var`, the element
//! types of a bare `Array` / `Set` / `Map` declaration or the inferred return type of a
//! function, extract a variable, extract a function, convert a counting `for` to a `for … in`
//! interval, convert an `if` / `else if` chain testing one value to a `switch`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use leekscript_analysis::Type;
use leekscript_syntax::Span;
use leekscript_syntax::ast::*;
use lsp_types as lsp;
use lsp_types::{CodeAction, CodeActionKind, CodeActionOrCommand, Range, TextEdit};

use crate::index::Sym;
use crate::lines::LineMap;
use crate::program::Analysed;
use crate::uri::path_to_uri;
use crate::walk::{Node, walk, walk_expr};
use crate::workspace::{Entry, Workspace};

/// Diagnostic code of an `include` none of whose declarations the program uses.
pub const UNUSED_INCLUDE: &str = "UNUSED_INCLUDE";

/// What the actions work on: the file's text and its analysed program (when the analysed text
/// is the current one).
struct Ctx<'a> {
    path: &'a Path,
    text: &'a str,
    lines: LineMap,
    entry: Option<(&'a Entry, usize)>,
}

impl<'a> Ctx<'a> {
    fn prog(&self) -> Option<(&'a Analysed, usize)> {
        self.entry.map(|(e, fi)| (&e.prog, fi))
    }

    fn offset(&self, p: lsp::Position) -> usize {
        self.lines.offset(self.text, p)
    }

    fn range(&self, s: usize, e: usize) -> Range {
        self.lines.range(self.text, s, e)
    }

    /// A file offset of a combined span of the program.
    fn local(&self, span: Span) -> (usize, usize) {
        let (p, fi) = self.prog().expect("program");
        let start = p.files[fi].start;
        (span.start as usize - start, span.end as usize - start)
    }

    fn edit(&self, s: usize, e: usize, new_text: impl Into<String>) -> TextEdit {
        TextEdit {
            range: self.range(s, e),
            new_text: new_text.into(),
        }
    }

    /// The statements of this file in the program.
    fn statements(&self) -> Vec<&'a Stmt> {
        let Some((p, fi)) = self.prog() else {
            return Vec::new();
        };
        p.ast
            .statements
            .iter()
            .filter(|s| p.locate(s.span.start as usize).0 == fi)
            .collect()
    }
}

#[allow(clippy::mutable_key_type)] // `Uri` keys: hashed by their text.
fn action(
    title: String,
    kind: CodeActionKind,
    path: &Path,
    edits: Vec<TextEdit>,
    diag: Option<&lsp::Diagnostic>,
    preferred: bool,
) -> CodeActionOrCommand {
    let mut changes = HashMap::new();
    changes.insert(path_to_uri(path), edits);
    CodeActionOrCommand::CodeAction(CodeAction {
        title,
        kind: Some(kind),
        diagnostics: diag.map(|d| vec![d.clone()]),
        edit: Some(lsp::WorkspaceEdit {
            changes: Some(changes),
            ..Default::default()
        }),
        command: None,
        is_preferred: preferred.then_some(true),
        disabled: None,
        data: None,
    })
}

fn code_of(d: &lsp::Diagnostic) -> &str {
    match &d.code {
        Some(lsp::NumberOrString::String(s)) => s,
        _ => "",
    }
}

/// `textDocument/codeAction`.
pub fn code_actions(
    ws: &mut Workspace,
    path: &Path,
    range: Range,
    diagnostics: &[lsp::Diagnostic],
    only: Option<&[CodeActionKind]>,
) -> Vec<CodeActionOrCommand> {
    let Some(text) = ws.read(path) else {
        return Vec::new();
    };
    // Candidates for missing includes, found before borrowing the programs.
    let unknown: Vec<String> = diagnostics
        .iter()
        .filter(|d| code_of(d) == "UNKNOWN_VARIABLE_OR_FUNCTION")
        .filter_map(|d| {
            let lines = LineMap::new(&text);
            let (s, e) = (
                lines.offset(&text, d.range.start),
                lines.offset(&text, d.range.end),
            );
            text.get(s..e).map(str::to_string)
        })
        .collect();
    let declaring: Vec<(String, Vec<PathBuf>)> = unknown
        .iter()
        .map(|n| (n.clone(), declaring_files(ws, path, n)))
        .collect();
    // Known names close to unknown ones: what completion offers where they are written.
    let suggestions: Vec<(usize, String, Vec<String>)> = diagnostics
        .iter()
        .enumerate()
        .filter(|(_, d)| crate::fixes::UNKNOWN_NAME_CODES.contains(&code_of(d)))
        .filter_map(|(i, d)| {
            let lines = LineMap::new(&text);
            let (s, e) = (
                lines.offset(&text, d.range.start),
                lines.offset(&text, d.range.end),
            );
            let name = text.get(s..e)?.to_string();
            let items = crate::features::completion(ws, path, d.range.end);
            let known = items
                .iter()
                .filter(|it| it.kind != Some(lsp::CompletionItemKind::KEYWORD))
                .map(|it| it.label.as_str());
            let found = crate::fixes::closest(&name, known);
            (!found.is_empty()).then_some((i, name, found))
        })
        .collect();
    // lsx: the modules a name can be imported from.
    let modules = crate::program::is_lsx(path).then(|| crate::lsxmod::Modules::of(ws, path));
    let root = ws.project_of(path).root;
    let entry = ws
        .programs_of(path)
        .into_iter()
        .next()
        .filter(|(e, fi)| e.prog.files[*fi].text == text);
    let cx = Ctx {
        path,
        lines: LineMap::new(&text),
        text: &text,
        entry,
    };
    let wants = |k: &CodeActionKind| {
        only.is_none_or(|o| {
            o.iter().any(|w| {
                k.as_str() == w.as_str() || k.as_str().starts_with(&format!("{}.", w.as_str()))
            })
        })
    };
    let mut out = Vec::new();
    if wants(&CodeActionKind::QUICKFIX) {
        for (i, d) in diagnostics.iter().enumerate() {
            if let Some(m) = &modules {
                match code_of(d) {
                    crate::lints::code::NOT_IMPORTED | "UNKNOWN_VARIABLE_OR_FUNCTION" => {
                        out.extend(import_name(&cx, m, d));
                    }
                    crate::lints::code::UNUSED_IMPORT => {
                        let name = &text[cx.offset(d.range.start)..cx.offset(d.range.end)];
                        if let Some(edit) = m.unimport_edit(&text, name) {
                            out.push(action(
                                format!("Remove unused import `{name}`"),
                                CodeActionKind::QUICKFIX,
                                path,
                                vec![edit],
                                Some(d),
                                true,
                            ));
                        }
                    }
                    _ => {}
                }
            }
            match code_of(d) {
                "END_OF_INSTRUCTION_EXPECTED" => out.extend(missing_semicolon(&cx, d)),
                "UNUSED_VARIABLE" | "UNUSED_PARAMETER" => out.extend(unused_variable(&cx, d)),
                "UNUSED_FUNCTION" => out.extend(unused_function(&cx, d)),
                UNUSED_INCLUDE => out.extend(unused_include(&cx, d)),
                "UNKNOWN_VARIABLE_OR_FUNCTION" => {
                    let s = cx.offset(d.range.start);
                    let e = cx.offset(d.range.end);
                    let name = &text[s..e.max(s)];
                    if let Some((_, files)) = declaring.iter().find(|(n, _)| n == name) {
                        out.extend(add_include(&cx, &root, d, name, files));
                    }
                }
                "CLASS_MEMBER_DOES_NOT_EXIST" | "CLASS_STATIC_MEMBER_DOES_NOT_EXIST" => {
                    out.extend(missing_member(&cx, d));
                }
                _ => {}
            }
            if let Some((_, name, found)) = suggestions.iter().find(|(j, ..)| *j == i) {
                out.extend(crate::fixes::did_you_mean(
                    &path_to_uri(path),
                    d,
                    name,
                    found,
                ));
            }
        }
    }
    if cx.entry.is_some() {
        let (s, e) = (cx.offset(range.start), cx.offset(range.end));
        if wants(&CodeActionKind::REFACTOR_REWRITE) {
            out.extend(add_types(&cx, s));
            out.extend(for_to_interval(&cx, s));
            out.extend(if_to_switch(&cx, s));
        }
        if wants(&CodeActionKind::REFACTOR_EXTRACT) && e > s {
            out.extend(extract_variable(&cx, s, e));
            out.extend(extract_function(&cx, s, e));
        }
    }
    out
}

/// The resolved `include` statements of a program: (including file, statement, included file).
pub fn include_edges(e: &Entry) -> Vec<(usize, Span, usize)> {
    let p = &e.prog;
    let root = &e.project.root;
    p.ast
        .statements
        .iter()
        .filter_map(|st| {
            let StmtKind::Include(inc) = &st.kind else {
                return None;
            };
            let fi = p.locate(st.span.start as usize).0;
            let t = crate::workspace::resolve_include(root, &p.files[fi].path, &inc.path.value)
                .and_then(|t| p.file_index(&t))?;
            Some((fi, st.span, t))
        })
        .collect()
}

/// The `include` statements of a program whose included files (with what they include) declare
/// nothing the rest of the program uses and run nothing at load: (file, start, end), offsets
/// in the file.
pub fn unused_includes(e: &Entry) -> Vec<(usize, usize, usize)> {
    let p = &e.prog;
    if p.parse_error {
        return Vec::new();
    }
    let n = p.files.len();
    let file_of = |at: u32| p.locate(at as usize).0;
    let includes = include_edges(e);
    if includes.is_empty() {
        return Vec::new();
    }
    let mut edges = vec![Vec::new(); n];
    for &(fi, _, t) in &includes {
        edges[fi].push(t);
    }
    // Files with code that runs when they are loaded.
    let mut effects = vec![false; n];
    for s in &p.ast.statements {
        let runs = match &s.kind {
            StmtKind::Function(_) | StmtKind::Class(_) | StmtKind::Include(_) | StmtKind::Empty => {
                false
            }
            StmtKind::Var(VarDecl { items, .. }) | StmtKind::Global(GlobalDecl { items, .. }) => {
                items.iter().any(|i| i.init.as_ref().is_some_and(has_call))
            }
            _ => true,
        };
        if runs {
            effects[file_of(s.span.start)] = true;
        }
    }
    // Each use of a user symbol: (file of the use, file of its first declaration).
    let mut decl_file: HashMap<&Sym, usize> = HashMap::new();
    for o in p.index.occs.iter().filter(|o| o.decl) {
        decl_file
            .entry(&o.sym)
            .or_insert_with(|| file_of(o.span.start));
    }
    let mut uses: Vec<(usize, usize)> = p
        .index
        .occs
        .iter()
        .filter(|o| !o.decl)
        .filter_map(|o| Some((file_of(o.span.start), *decl_file.get(&o.sym)?)))
        .filter(|(u, d)| u != d)
        .collect();
    uses.sort_unstable();
    uses.dedup();
    let mut out = Vec::new();
    for &(fi, span, t) in &includes {
        // The included file and what it includes.
        let mut set = vec![false; n];
        let mut stack = vec![t];
        while let Some(x) = stack.pop() {
            if !std::mem::replace(&mut set[x], true) {
                stack.extend(edges[x].iter().copied());
            }
        }
        if set[fi] || set[0] || (0..n).any(|f| set[f] && effects[f]) {
            continue;
        }
        if !uses.iter().any(|&(u, d)| set[d] && !set[u]) {
            let base = p.files[fi].start;
            out.push((fi, span.start as usize - base, span.end as usize - base));
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Text helpers
// ---------------------------------------------------------------------------------------------

/// Whether the name at `start..end` of a text is assigned (`x = …`, `x += …`, `x++`, `++x`).
pub fn is_assigned(text: &str, start: usize, end: usize) -> bool {
    let after = text[end..].trim_start();
    let before = text[..start].trim_end();
    if after.starts_with("++") || after.starts_with("--") {
        return true;
    }
    if before.ends_with("++") || before.ends_with("--") {
        return true;
    }
    // `.x =` is a field write of the name too; `==`, `=>` and comparisons are not writes.
    let ops = [
        "=", "+=", "-=", "*=", "/=", "\\=", "%=", "**=", "<<=", ">>=", ">>>=", "&=", "|=", "^=",
        "??=",
    ];
    ops.iter()
        .any(|op| after.starts_with(op) && !after[op.len()..].starts_with(['=', '>']))
}

/// The indentation of the line containing an offset.
fn indent_at(text: &str, at: usize) -> &str {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line = &text[start..];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// One level of indentation, as the file writes it.
fn indent_unit(text: &str) -> &'static str {
    let tabs = text.lines().filter(|l| l.starts_with('\t')).count();
    let spaces = text.lines().filter(|l| l.starts_with("    ")).count();
    if spaces > tabs { "    " } else { "\t" }
}

/// Whether the file ends its statements with `;`.
fn semicolons(text: &str) -> bool {
    let code: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|l| {
            let t = l.trim_start();
            !t.is_empty() && !t.starts_with("//") && !t.starts_with('*') && !t.starts_with("/*")
        })
        .collect();
    let with = code.iter().filter(|l| l.ends_with(';')).count();
    with * 4 >= code.len()
}

/// `text` re-indented: its common indentation replaced by `indent` (blank lines stay empty).
fn reindent(text: &str, indent: &str) -> String {
    let common = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start_matches([' ', '\t']).len())
        .min()
        .unwrap_or(0);
    text.lines()
        .map(|l| {
            if l.trim().is_empty() {
                String::new()
            } else {
                format!(
                    "{indent}{}",
                    &l[common.min(l.len() - l.trim_start().len())..]
                )
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The range of whole lines covering `s..e` when nothing else is on them (with the line
/// break), else `s..e` itself.
fn whole_lines(text: &str, s: usize, e: usize) -> (usize, usize) {
    let ls = text[..s].rfind('\n').map_or(0, |i| i + 1);
    let le = text[e..].find('\n').map_or(text.len(), |i| e + i + 1);
    let before = &text[ls..s];
    let after = text[e..le].trim_end_matches(['\n', '\r']);
    let after = after.trim_start_matches(';');
    if before.trim().is_empty() && after.trim().is_empty() {
        (ls, le)
    } else {
        (s, e)
    }
}

// ---------------------------------------------------------------------------------------------
// Quick fixes
// ---------------------------------------------------------------------------------------------

/// `END_OF_INSTRUCTION_EXPECTED` (a `for` header without `;`): the diagnostic is on the token
/// after the one that should have been a `;`; the `;` goes after the token before that one.
fn missing_semicolon(cx: &Ctx<'_>, d: &lsp::Diagnostic) -> Option<CodeActionOrCommand> {
    let at = cx.offset(d.range.start);
    let lexed = leekscript_syntax::lexer::lex(cx.text, leekscript_syntax::Version::V4);
    let toks: Vec<_> = lexed.tokens.iter().filter(|t| !t.synthetic).collect();
    let k = toks.iter().position(|t| t.span.start as usize >= at)?;
    let prev = toks.get(k.checked_sub(2)?)?;
    let pos = prev.span.end as usize;
    Some(action(
        "Insert missing `;`".into(),
        CodeActionKind::QUICKFIX,
        cx.path,
        vec![cx.edit(pos, pos, ";")],
        Some(d),
        true,
    ))
}

/// The statement and item declaring the variable whose name starts at `at` (file offset).
fn var_decl_at<'a>(cx: &Ctx<'a>, at: usize) -> Option<(&'a Stmt, &'a [VarItem], usize)> {
    let mut found = None;
    for s in cx.statements() {
        walk(std::slice::from_ref(s), &mut |n, enter| {
            if !enter || found.is_some() {
                return false;
            }
            if let Node::Stmt(st) = n {
                let items = match &st.kind {
                    StmtKind::Var(v) => Some(&v.items[..]),
                    StmtKind::Global(g) => Some(&g.items[..]),
                    _ => None,
                };
                if let Some(items) = items
                    && let Some(i) = items.iter().position(|it| cx.local(it.name.span).0 == at)
                {
                    found = Some((st, items, i));
                    return false;
                }
            }
            true
        });
    }
    found
}

fn has_call(e: &Expr) -> bool {
    let mut call = false;
    walk_expr(e, &mut |n, enter| {
        if enter
            && let Node::Expr(x) = n
            && matches!(
                x.kind,
                ExprKind::Call { .. }
                    | ExprKind::Unary {
                        op: UnaryOp::New | UnaryOp::PreInc | UnaryOp::PreDec,
                        ..
                    }
                    | ExprKind::Postfix {
                        op: PostfixOp::Inc | PostfixOp::Dec,
                        ..
                    }
            )
        {
            call = true;
        }
        !call
    });
    call || matches!(e.kind, ExprKind::Binary { op, .. } if is_assign(op))
}

fn is_assign(op: BinaryOp) -> bool {
    use BinaryOp::*;
    matches!(
        op,
        Assign
            | AddAssign
            | SubAssign
            | MulAssign
            | DivAssign
            | IntDivAssign
            | ModAssign
            | PowAssign
            | ShlAssign
            | ShrAssign
            | UShrAssign
            | BitAndAssign
            | BitOrAssign
            | BitXorAssign
            | CoalesceAssign
    )
}

fn unused_variable(cx: &Ctx<'_>, d: &lsp::Diagnostic) -> Vec<CodeActionOrCommand> {
    let at = cx.offset(d.range.start);
    let end = cx.offset(d.range.end);
    let name = &cx.text[at..end.max(at)];
    let mut out = Vec::new();
    if let Some((st, items, i)) = var_decl_at(cx, at) {
        let item = &items[i];
        let (ss, se) = cx.local(st.span);
        let edit = if items.len() == 1 {
            match &item.init {
                Some(init) if has_call(init) => {
                    // Keep the value's effects.
                    let (is, ie) = cx.local(init.span);
                    out.push(action(
                        format!("Remove `{name}`, keep its value"),
                        CodeActionKind::QUICKFIX,
                        cx.path,
                        vec![cx.edit(ss, is, ""), cx.edit(ie, ie.max(se.min(ie)), "")],
                        Some(d),
                        true,
                    ));
                    None
                }
                _ => {
                    let (s, e) = whole_lines(cx.text, ss, se);
                    Some(cx.edit(s, e, ""))
                }
            }
        } else {
            // `var a = 1, b = 2`: the item and one comma.
            let (is, ie) = cx.local(item.span);
            Some(if i + 1 < items.len() {
                let next = cx.local(items[i + 1].span).0;
                cx.edit(is, next, "")
            } else {
                let prev = cx.local(items[i - 1].span).1;
                cx.edit(prev, ie, "")
            })
        };
        if let Some(e) = edit {
            out.push(action(
                format!("Remove unused variable `{name}`"),
                CodeActionKind::QUICKFIX,
                cx.path,
                vec![e],
                Some(d),
                true,
            ));
        }
    } else if !name.is_empty() && !name.starts_with('_') {
        out.push(action(
            format!("Rename to `_{name}`"),
            CodeActionKind::QUICKFIX,
            cx.path,
            vec![cx.edit(at, end, format!("_{name}"))],
            Some(d),
            true,
        ));
    }
    out
}

fn unused_function(cx: &Ctx<'_>, d: &lsp::Diagnostic) -> Option<CodeActionOrCommand> {
    let (p, _) = cx.prog()?;
    let at = cx.offset(d.range.start);
    let st = cx
        .statements()
        .into_iter()
        .find(|s| matches!(&s.kind, StmtKind::Function(f) if cx.local(f.name.span).0 == at))?;
    let mut span = st.span;
    if let Some(doc) = p.doc_span(st.span) {
        span.start = doc.start;
    }
    let (s, e) = cx.local(span);
    let (s, e) = whole_lines(cx.text, s, e);
    let name = &cx.text[at..cx.offset(d.range.end)];
    Some(action(
        format!("Remove unused function `{name}`"),
        CodeActionKind::QUICKFIX,
        cx.path,
        vec![cx.edit(s, e, "")],
        Some(d),
        true,
    ))
}

/// lsx: imports of the name at a diagnostic, one per module exporting it.
fn import_name(
    cx: &Ctx<'_>,
    m: &crate::lsxmod::Modules,
    d: &lsp::Diagnostic,
) -> Vec<CodeActionOrCommand> {
    let name = &cx.text[cx.offset(d.range.start)..cx.offset(d.range.end)];
    let from: Vec<&crate::lsxmod::Exported> =
        m.exported.iter().filter(|x| x.name == name).collect();
    from.iter()
        .map(|x| {
            action(
                format!("Import `{name}` from \"{}\"", x.path),
                CodeActionKind::QUICKFIX,
                cx.path,
                vec![m.import_edit(cx.text, &x.path, name)],
                Some(d),
                from.len() == 1,
            )
        })
        .collect()
}

fn unused_include(cx: &Ctx<'_>, d: &lsp::Diagnostic) -> Option<CodeActionOrCommand> {
    let (s, e) = (cx.offset(d.range.start), cx.offset(d.range.end));
    let (s, e) = whole_lines(cx.text, s, e);
    Some(action(
        "Remove unused include".into(),
        CodeActionKind::QUICKFIX,
        cx.path,
        vec![cx.edit(s, e, "")],
        Some(d),
        true,
    ))
}

/// The other source files of the project declaring `name` at top level (function, class,
/// global), excluding the programs `path` belongs to.
fn declaring_files(ws: &mut Workspace, path: &Path, name: &str) -> Vec<PathBuf> {
    let project = ws.project_of(path);
    let version = project
        .config
        .language_version()
        .unwrap_or(ws.settings.version);
    let in_program: Vec<PathBuf> = ws
        .programs_of(path)
        .iter()
        .flat_map(|(e, _)| e.prog.files.iter().map(|f| f.path.clone()))
        .collect();
    let mut out = Vec::new();
    for f in ws.project_files(&project.root) {
        if f == path || in_program.contains(&f) {
            continue;
        }
        if ws.graph.outline(&f, &ws.docs, version).declares(name) {
            out.push(f);
        }
    }
    out.truncate(5);
    out
}

/// The include path of `target` written in `from` (relative to its folder, `..` allowed).
pub fn include_path(root: &Path, from: &Path, target: &Path) -> String {
    let rel = |p: &Path| -> Vec<String> {
        p.strip_prefix(root)
            .unwrap_or(p)
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect()
    };
    let mut dir = rel(from);
    dir.pop();
    let to = rel(target);
    let common = dir.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = vec!["..".to_string(); dir.len() - common];
    parts.extend(to[common..].iter().cloned());
    parts.join("/")
}

/// "Create field / method" for a member a user class lacks (`this.m`, `x.m`, `C.m`).
fn missing_member(cx: &Ctx<'_>, d: &lsp::Diagnostic) -> Option<CodeActionOrCommand> {
    let (p, fi) = cx.prog()?;
    let (s, e) = (cx.offset(d.range.start), cx.offset(d.range.end));
    let member = cx.text.get(s..e)?;
    // The message's parameters: `member, object, Class` or, for statics, `Class, member`.
    let params: Vec<&str> = d.message.split_once(": ")?.1.split(", ").collect();
    let statics = code_of(d) == "CLASS_STATIC_MEMBER_DOES_NOT_EXIST";
    let class = if statics {
        *params.first()?
    } else {
        *params.last()?
    };
    if !p.analysis.class_names.contains_key(class) {
        return None;
    }
    let base = p.files[fi].start;
    let span = Span {
        start: (s + base) as u32,
        end: (e + base) as u32,
    };
    let usage = crate::fixes::member_use(p, span);
    crate::fixes::create_member(p, d, class, member, statics, &usage)
}

fn add_include(
    cx: &Ctx<'_>,
    root: &Path,
    d: &lsp::Diagnostic,
    name: &str,
    files: &[PathBuf],
) -> Vec<CodeActionOrCommand> {
    let lexed = leekscript_syntax::lexer::lex(cx.text, leekscript_syntax::Version::V4);
    // After the last `include(…)` line, else after the leading comments.
    let toks = &lexed.tokens;
    let mut at = None;
    let mut semi = true;
    for (i, t) in toks.iter().enumerate() {
        if t.kind
            == leekscript_syntax::token::TokenKind::Keyword(
                leekscript_syntax::token::Keyword::Include,
            )
        {
            let close = toks[i..]
                .iter()
                .find(|t| t.kind == leekscript_syntax::token::TokenKind::RParen);
            if let Some(c) = close {
                let end = c.span.end as usize;
                semi = cx.text[end..].starts_with(';');
                let le = cx.text[end..]
                    .find('\n')
                    .map_or(cx.text.len(), |j| end + j + 1);
                at = Some(le);
            }
        }
    }
    let at = at.unwrap_or_else(|| {
        let first = toks
            .iter()
            .find(|t| !t.synthetic && t.kind != leekscript_syntax::token::TokenKind::Eof)
            .map_or(cx.text.len(), |t| t.span.start as usize);
        let lead_comments_end = lexed
            .comments
            .iter()
            .filter(|c| (c.span.end as usize) <= first)
            .map(|c| c.span.end as usize)
            .max();
        match lead_comments_end {
            Some(e) => cx.text[e..].find('\n').map_or(cx.text.len(), |j| e + j + 1),
            None => 0,
        }
    });
    files
        .iter()
        .map(|f| {
            let p = include_path(root, cx.path, f);
            let line = format!("include(\"{p}\"){}\n", if semi { ";" } else { "" });
            let mut text = line;
            if at == cx.text.len() && !cx.text.ends_with('\n') && !cx.text.is_empty() {
                text.insert(0, '\n');
            }
            action(
                format!("Add `include(\"{p}\")` (declares `{name}`)"),
                CodeActionKind::QUICKFIX,
                cx.path,
                vec![cx.edit(at, at, text)],
                Some(d),
                files.len() == 1,
            )
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Refactorings
// ---------------------------------------------------------------------------------------------

/// The nodes containing `at` (file offset), outermost first.
fn ancestors<'a>(cx: &Ctx<'a>, s: usize, e: usize) -> Vec<Node<'a>> {
    let Some((p, fi)) = cx.prog() else {
        return Vec::new();
    };
    let base = p.files[fi].start;
    let (gs, ge) = ((s + base) as u32, (e + base) as u32);
    let mut out = Vec::new();
    for st in cx.statements() {
        if !(st.span.start <= gs && ge <= st.span.end) {
            continue;
        }
        walk(std::slice::from_ref(st), &mut |n, enter| {
            if !enter {
                return true;
            }
            let sp = n.span();
            if sp.start <= gs && ge <= sp.end {
                out.push(n);
                true
            } else {
                false
            }
        });
    }
    out
}

/// A type as LeekScript writes it, when it can be written.
pub(crate) fn writable(p: &Analysed, t: &Type) -> Option<String> {
    if p.version.number() < 4 {
        return None;
    }
    let bad = |t: &Type| {
        matches!(
            t,
            Type::Any
                | Type::Error
                | Type::Warning
                | Type::Empty
                | Type::Null
                | Type::Void
                | Type::Function(_)
                | Type::ClassValue(_)
                | Type::Object
        )
    };
    if bad(t) || t.members().iter().any(bad) {
        return None;
    }
    let s = t.display(&p.analysis);
    (!s.contains('?') && !s.contains("never")).then_some(s)
}

/// Writes the inferred type of a `var` declaration (`var x = 1` → `integer x = 1`) and the
/// inferred return type of a function without one (cursor on its header).
fn add_types(cx: &Ctx<'_>, at: usize) -> Vec<CodeActionOrCommand> {
    let Some((p, _)) = cx.prog() else {
        return Vec::new();
    };
    let a = &p.analysis;
    let nodes = ancestors(cx, at, at);
    let Some(Node::Stmt(st)) = nodes.iter().rev().find(|n| matches!(n, Node::Stmt(_))) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match &st.kind {
        StmtKind::Var(v) => {
            if let DeclKind::Typed(ty) = &v.kind {
                if let [item] = &v.items[..]
                    && let Some(init) = &item.init
                    && let Some((span, t)) = crate::fixes::type_arguments(p, ty, init)
                {
                    let (s, e) = cx.local(span);
                    out.push(action(
                        format!("Declare the element types `{t}`"),
                        CodeActionKind::REFACTOR_REWRITE,
                        cx.path,
                        vec![cx.edit(s, e, t)],
                        None,
                        false,
                    ));
                }
                return out;
            }
            let DeclKind::Var(kw) = &v.kind else {
                return out;
            };
            let types: Vec<Option<Type>> = v
                .items
                .iter()
                .map(|i| p.index.var_types.get(&a.decl(i)?).cloned())
                .collect();
            let Some(Some(first)) = types.first() else {
                return out;
            };
            if v.items.iter().any(|i| i.init.is_none())
                || types.iter().any(|t| t.as_ref() != Some(first))
            {
                return out;
            }
            if let Some(t) = writable(p, first) {
                let (s, e) = cx.local(*kw);
                out.push(action(
                    format!("Declare the type `{t}`"),
                    CodeActionKind::REFACTOR_REWRITE,
                    cx.path,
                    vec![cx.edit(s, e, t)],
                    None,
                    false,
                ));
            }
        }
        StmtKind::Function(f) => {
            if f.ret.is_none()
                && at <= cx.local(f.body.span).0
                && let Some(id) = a.func_of(&**f)
                && let Some(t) = crate::inlay::return_type(p, id, &f.body)
                && let Some(t) = writable(p, &t)
                && let Some(close) = cx.text[..cx.local(f.body.span).0].rfind(')')
            {
                out.push(action(
                    format!("Declare the return type `{t}`"),
                    CodeActionKind::REFACTOR_REWRITE,
                    cx.path,
                    vec![cx.edit(close + 1, close + 1, format!(" -> {t}"))],
                    None,
                    false,
                ));
            }
        }
        _ => {}
    }
    out
}

/// Whether a statement list container is the parent of a node.
fn is_container(n: &Node<'_>) -> bool {
    matches!(n, Node::Block(_) | Node::Clause(_))
}

/// The innermost statement among `nodes` (outermost first) that sits directly in a block,
/// a `switch` clause or the main block, with its index in `nodes`.
fn anchor(nodes: &[Node<'_>]) -> Option<usize> {
    (0..nodes.len())
        .rev()
        .find(|&i| matches!(nodes[i], Node::Stmt(_)) && (i == 0 || is_container(&nodes[i - 1])))
}

/// A name not used by any local, global, function or class of the program.
fn fresh(p: &Analysed, base: &str) -> String {
    let a = &p.analysis;
    let taken = |n: &str| {
        a.vars.iter().any(|v| v.name == n)
            || a.globals.iter().any(|g| g.name == n)
            || a.function_names.contains_key(n)
            || a.class_names.contains_key(n)
            || leekscript_syntax::token::is_reserved_word(n)
    };
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|i| format!("{base}{i}"))
        .find(|n| !taken(n))
        .unwrap_or_default()
}

/// A variable name for an expression: `cell` for `getCell(x)`, `life` for `e.life`.
fn suggest_name(e: &Expr) -> String {
    let raw = match &e.kind {
        ExprKind::Call { callee, .. } => match &callee.kind {
            ExprKind::Ident(n) => n.clone(),
            ExprKind::Member { name, .. } => name.name.clone(),
            _ => String::new(),
        },
        ExprKind::Member { name, .. } => name.name.clone(),
        _ => String::new(),
    };
    let trimmed = ["get", "compute", "find", "read", "is"]
        .iter()
        .find_map(|p| {
            raw.strip_prefix(p)
                .filter(|r| r.chars().next().is_some_and(char::is_uppercase))
        })
        .unwrap_or(&raw);
    let mut chars = trimmed.chars();
    match chars.next() {
        Some(c) if c.is_alphabetic() => c.to_lowercase().chain(chars).collect(),
        _ => "value".into(),
    }
}

/// The expression exactly covering `s..e` (blanks around ignored), with its ancestors.
fn selected_expr<'a>(cx: &Ctx<'a>, s: usize, e: usize) -> Option<(Vec<Node<'a>>, &'a Expr)> {
    let sel = &cx.text[s..e];
    let s = s + (sel.len() - sel.trim_start().len());
    let e = e - (sel.len() - sel.trim_end().len());
    let nodes = ancestors(cx, s, e);
    let i = nodes.iter().rposition(|n| match n {
        Node::Expr(x) => cx.local(x.span) == (s, e),
        _ => false,
    })?;
    let Node::Expr(x) = nodes[i] else { return None };
    Some((nodes[..=i].to_vec(), x))
}

/// Whether moving an expression before the anchor statement keeps the order and number of
/// its evaluations: not in a loop condition, a lazy operand or a nested function.
fn hoistable(nodes: &[Node<'_>], anchor: usize, x: &Expr) -> bool {
    for w in nodes[anchor..].windows(2) {
        let (parent, child) = (w[0], w[1]);
        let cs = child.span();
        match parent {
            Node::Expr(pe) => match &pe.kind {
                ExprKind::Function(_) | ExprKind::Lambda(_) => return false,
                ExprKind::Binary { op, right, .. }
                    if matches!(
                        op,
                        BinaryOp::And | BinaryOp::Or | BinaryOp::Coalesce | BinaryOp::Elvis
                    ) && right.span == cs =>
                {
                    return false;
                }
                ExprKind::Ternary {
                    then, otherwise, ..
                } if then.span == cs || otherwise.span == cs => {
                    return false;
                }
                ExprKind::Binary { op, left, .. } if is_assign(*op) && left.span == cs => {
                    return false;
                }
                _ => {}
            },
            Node::Stmt(ps) => match &ps.kind {
                StmtKind::While(_) | StmtKind::DoWhile(_)
                    if !matches!(child, Node::Block(_) | Node::Stmt(_)) =>
                {
                    return false;
                }
                StmtKind::For(f) if f.cond.span == cs || f.incr.span == cs => return false,
                _ => {}
            },
            _ => {}
        }
    }
    // An assignment target or an increment operand cannot become a variable.
    !matches!(x.kind, ExprKind::Error)
}

fn extract_variable(cx: &Ctx<'_>, s: usize, e: usize) -> Option<CodeActionOrCommand> {
    let (p, _) = cx.prog()?;
    let (nodes, x) = selected_expr(cx, s, e)?;
    let ai = anchor(&nodes)?;
    if !hoistable(&nodes, ai, x) {
        return None;
    }
    if let Some(Node::Expr(parent)) = nodes.len().checked_sub(2).map(|i| nodes[i]) {
        match &parent.kind {
            ExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::Ref | UnaryOp::New,
                ..
            }
            | ExprKind::Postfix {
                op: PostfixOp::Inc | PostfixOp::Dec,
                ..
            } => return None,
            ExprKind::Call { callee, .. } if callee.span == x.span => return None,
            _ => {}
        }
    }
    let Node::Stmt(st) = nodes[ai] else {
        return None;
    };
    let (as_, _) = cx.local(st.span);
    let (xs, xe) = cx.local(x.span);
    let name = fresh(p, &suggest_name(x));
    let indent = indent_at(cx.text, as_);
    let semi = if semicolons(cx.text) { ";" } else { "" };
    let decl = format!("var {name} = {}{semi}\n{indent}", &cx.text[xs..xe]);
    Some(action(
        format!("Extract into variable `{name}`"),
        CodeActionKind::REFACTOR_EXTRACT,
        cx.path,
        vec![cx.edit(as_, as_, decl), cx.edit(xs, xe, name)],
        None,
        false,
    ))
}

/// What an extracted region (statements or an expression) needs.
struct Region {
    /// Locals declared before it and read in it (parameters), in order of first use.
    inputs: Vec<String>,
    /// Locals declared in it and used after it.
    outputs: Vec<String>,
}

/// Analyses the region `rs..re` (combined offsets) inside a function body ending at `scope_end`.
fn region(p: &Analysed, rs: u32, re: u32) -> Option<Region> {
    let a = &p.analysis;
    let mut inputs: Vec<String> = Vec::new();
    let mut outputs: Vec<String> = Vec::new();
    let (fi, _) = p.locate(rs as usize);
    let text = &p.files[fi].text;
    let base = p.files[fi].start;
    for o in p
        .index
        .occs
        .iter()
        .filter(|o| rs <= o.span.start && o.span.end <= re)
    {
        let Sym::Local(v) = &o.sym else { continue };
        let Some(decl) = p.index.decls(&o.sym).next() else {
            continue;
        };
        let name = a.vars[*v].name.clone();
        if decl.span.start < rs {
            // Declared before: an input; it must not be reassigned (passed by value).
            let (s, e) = (o.span.start as usize - base, o.span.end as usize - base);
            if is_assigned(text, s, e) {
                return None;
            }
            if !inputs.contains(&name) {
                inputs.push(name);
            }
        } else if o.decl
            && p.index.refs(&o.sym).any(|r| r.span.start >= re)
            && !outputs.contains(&name)
        {
            outputs.push(name);
        }
    }
    Some(Region { inputs, outputs })
}

/// Whether a region may move into a function: no `return`, no `break` / `continue` leaving
/// it, no `this` / `super` / `class`.
fn movable(nodes: &[Node<'_>]) -> bool {
    let mut ok = true;
    for n in nodes {
        let mut loops = 0usize;
        let f = &mut |m: Node<'_>, enter: bool| {
            let looping = matches!(
                m,
                Node::Stmt(Stmt {
                    kind: StmtKind::While(_)
                        | StmtKind::DoWhile(_)
                        | StmtKind::For(_)
                        | StmtKind::ForIn(_)
                        | StmtKind::ForIt(_)
                        | StmtKind::Switch(_),
                    ..
                })
            );
            if looping {
                if enter {
                    loops += 1;
                } else {
                    loops -= 1;
                }
            }
            if !enter {
                return true;
            }
            match m {
                Node::Stmt(s) => match s.kind {
                    StmtKind::Return(_) => ok = false,
                    StmtKind::Break | StmtKind::Continue if loops == 0 => ok = false,
                    _ => {}
                },
                Node::Expr(x) => match x.kind {
                    ExprKind::This | ExprKind::Super | ExprKind::Class => ok = false,
                    // A nested function may return and use `this` for itself.
                    ExprKind::Function(_) | ExprKind::Lambda(_) => return false,
                    _ => {}
                },
                _ => {}
            }
            ok
        };
        match n {
            Node::Stmt(s) => walk(std::slice::from_ref(*s), f),
            Node::Expr(x) => walk_expr(x, f),
            _ => {}
        }
    }
    ok
}

fn extract_function(cx: &Ctx<'_>, s: usize, e: usize) -> Option<CodeActionOrCommand> {
    let (p, fi) = cx.prog()?;
    let base = p.files[fi].start;
    let sel = &cx.text[s..e];
    let (s, e) = (
        s + (sel.len() - sel.trim_start().len()),
        e - (sel.len() - sel.trim_end().len()),
    );
    let nodes = ancestors(cx, s, e);
    let unit = indent_unit(cx.text);
    let semi = if semicolons(cx.text) { ";" } else { "" };
    // The statements selected: the children of the innermost container covering the
    // selection, when the selection covers whole ones.
    let (moved, top, expr): (Vec<Node<'_>>, &Stmt, Option<&Expr>) =
        if let Some((enodes, x)) = selected_expr(cx, s, e) {
            let ai = anchor(&enodes)?;
            if !hoistable(&enodes, ai, x) {
                return None;
            }
            let Node::Stmt(top) = enodes[0] else {
                return None;
            };
            (vec![Node::Expr(x)], top, Some(x))
        } else {
            let container = nodes.iter().rposition(is_container);
            let list: Vec<&Stmt> = match container.map(|i| nodes[i]) {
                Some(Node::Block(b)) => b.statements.iter().collect(),
                Some(Node::Clause(c)) => c.body.iter().collect(),
                _ => cx.statements(),
            };
            let chosen: Vec<&Stmt> = list
                .into_iter()
                .filter(|st| {
                    let (a, b) = cx.local(st.span);
                    s <= a && b <= e
                })
                .collect();
            let (first, last) = (chosen.first()?, chosen.last()?);
            // Nothing else of the selection may be outside these statements.
            if cx.text[s..cx.local(first.span).0].trim() != ""
                || cx.text[cx.local(last.span).1..e].trim() != ""
            {
                return None;
            }
            if chosen.iter().any(|st| {
                matches!(
                    st.kind,
                    StmtKind::Function(_)
                        | StmtKind::Class(_)
                        | StmtKind::Include(_)
                        | StmtKind::Global(_)
                )
            }) {
                return None;
            }
            let top = match nodes.first() {
                Some(Node::Stmt(t)) if container.is_some() => *t,
                _ => *first,
            };
            (chosen.into_iter().map(Node::Stmt).collect(), top, None)
        };
    if !movable(&moved) {
        return None;
    }
    let (rs, re) = (moved.first()?.span().start, moved.last()?.span().end);
    let r = region(p, rs, re)?;
    if expr.is_none() && r.outputs.len() > 1 {
        return None;
    }
    let name = fresh(p, "extracted");
    let params = r.inputs.join(", ");
    let (ts, _) = cx.local(top.span);
    // The top-level statement must start its line.
    let line_start = cx.text[..ts].rfind('\n').map_or(0, |i| i + 1);
    if !cx.text[line_start..ts].trim().is_empty() {
        return None;
    }
    let (ms, me) = (rs as usize - base, re as usize - base);
    let (body, call) = match expr {
        Some(_) => (
            format!("{unit}return {}{semi}", &cx.text[ms..me]),
            format!("{name}({params})"),
        ),
        None => {
            let from = cx.text[..ms].rfind('\n').map_or(0, |i| i + 1);
            let mut body = reindent(&cx.text[from..me], unit);
            let call_indent = indent_at(cx.text, ms);
            let call = match r.outputs.first() {
                Some(out) => {
                    body.push_str(&format!("\n{unit}return {out}{semi}"));
                    format!("var {out} = {name}({params}){semi}")
                }
                None => format!("{name}({params}){semi}"),
            };
            let _ = call_indent;
            (body, call)
        }
    };
    let function = format!("function {name}({params}) {{\n{body}\n}}\n\n");
    let title = if expr.is_some() {
        format!("Extract expression into function `{name}`")
    } else {
        format!("Extract into function `{name}`")
    };
    Some(action(
        title,
        CodeActionKind::REFACTOR_EXTRACT,
        cx.path,
        vec![
            cx.edit(line_start, line_start, function),
            cx.edit(ms, me, call),
        ],
        None,
        false,
    ))
}

/// `for (var i = a; i < b; i++)` → `for (integer i in [a..b[)` (`<=` → `[a..b]`).
fn for_to_interval(cx: &Ctx<'_>, at: usize) -> Option<CodeActionOrCommand> {
    let (p, _) = cx.prog()?;
    let a = &p.analysis;
    let nodes = ancestors(cx, at, at);
    let st = nodes.iter().rev().find_map(|n| match n {
        Node::Stmt(
            s @ Stmt {
                kind: StmtKind::For(_),
                ..
            },
        ) => Some(*s),
        _ => None,
    })?;
    let StmtKind::For(f) = &st.kind else {
        return None;
    };
    let name = &f.binding.name.name;
    if f.binding.reference.is_some() || matches!(f.binding.decl, ForDecl::None) {
        return None;
    }
    let is_var = |e: &Expr| matches!(&e.kind, ExprKind::Ident(n) if n == name);
    let (closed, bound) = match &f.cond.kind {
        ExprKind::Binary {
            op: op @ (BinaryOp::Lt | BinaryOp::Le),
            left,
            right,
            ..
        } if is_var(left) => (*op == BinaryOp::Le, right),
        _ => return None,
    };
    let one =
        |e: &Expr| matches!(&e.kind, ExprKind::Number(n) if n.value == NumberValue::Integer(1));
    let step_ok = match &f.incr.kind {
        ExprKind::Postfix {
            op: PostfixOp::Inc,
            operand,
            ..
        }
        | ExprKind::Unary {
            op: UnaryOp::PreInc,
            operand,
            ..
        } => is_var(operand),
        ExprKind::Binary {
            op: BinaryOp::AddAssign,
            left,
            right,
            ..
        } => is_var(left) && one(right),
        _ => false,
    };
    if !step_ok {
        return None;
    }
    // The body must not assign the variable.
    let var = a.decl(&f.binding)?;
    let body_span = match &f.body {
        Body::Block(b) => b.span,
        Body::Single(s) => s.span,
        Body::Empty(sp) => *sp,
    };
    let (fi, _) = p.locate(st.span.start as usize);
    let base = p.files[fi].start;
    for o in p.index.refs(&Sym::Local(var)) {
        if body_span.start <= o.span.start
            && o.span.end <= body_span.end
            && is_assigned(
                &p.files[fi].text,
                o.span.start as usize - base,
                o.span.end as usize - base,
            )
        {
            return None;
        }
    }
    let decl = match &f.binding.decl {
        ForDecl::Typed(t) => {
            let (s, e) = cx.local(t.span);
            cx.text[s..e].to_string()
        }
        _ if p.version.number() >= 4 && matches!(a.type_of(&f.init), Type::Int) => {
            "integer".to_string()
        }
        _ => "var".to_string(),
    };
    let (is, ie) = cx.local(f.init.span);
    let (bs, be) = cx.local(bound.span);
    let close = if closed { "]" } else { "[" };
    let header = format!(
        "for ({decl} {name} in [{}..{}{close})",
        &cx.text[is..ie],
        &cx.text[bs..be]
    );
    let (ss, _) = cx.local(st.span);
    let (bodys, _) = cx.local(body_span);
    // From `for` to the `)` before the body.
    let close_paren = cx.text[..bodys].rfind(')')?;
    if close_paren < ss {
        return None;
    }
    Some(action(
        format!("Convert to `for ({decl} {name} in [a..b{close})`"),
        CodeActionKind::REFACTOR_REWRITE,
        cx.path,
        vec![cx.edit(ss, close_paren + 1, header)],
        None,
        false,
    ))
}

/// `if (x == 1) … else if (x == 2 || x == 3) … else …` → `switch (x) { case 1: … }`.
fn if_to_switch(cx: &Ctx<'_>, at: usize) -> Option<CodeActionOrCommand> {
    let (p, _) = cx.prog()?;
    if p.version.number() < 3 {
        return None;
    }
    let nodes = ancestors(cx, at, at);
    // The outermost `if` of a chain containing the cursor, in its header line.
    let st = nodes.iter().find_map(|n| match n {
        Node::Stmt(
            s @ Stmt {
                kind: StmtKind::If(_),
                ..
            },
        ) => Some(*s),
        _ => None,
    })?;
    let StmtKind::If(first) = &st.kind else {
        return None;
    };
    let text = cx.text;
    let src = |e: &Expr| {
        let (s, t) = cx.local(e.span);
        text[s..t].to_string()
    };
    let is_label = |e: &Expr| match &e.kind {
        ExprKind::Number(_) | ExprKind::String(_) | ExprKind::Bool(_) | ExprKind::Null => true,
        ExprKind::Unary {
            op: UnaryOp::Neg,
            operand,
            ..
        } => matches!(operand.kind, ExprKind::Number(_)),
        ExprKind::Ident(_) => p
            .index
            .occ_at(e.span.start as usize)
            .is_some_and(|o| o.span == e.span && matches!(o.sym, Sym::Constant(_))),
        _ => false,
    };
    let simple_subject = |e: &Expr| {
        let mut ok = true;
        walk_expr(e, &mut |n, enter| {
            if enter
                && let Node::Expr(x) = n
                && !matches!(
                    x.kind,
                    ExprKind::Ident(_)
                        | ExprKind::Member { .. }
                        | ExprKind::This
                        | ExprKind::Index { .. }
                        | ExprKind::Number(_)
                        | ExprKind::String(_)
                )
            {
                ok = false;
            }
            ok
        });
        ok
    };
    // The labels of a condition `s == l || s == m`, checking the subject.
    let mut subject: Option<String> = None;
    let mut labels_of = |e: &Expr| -> Option<Vec<String>> {
        let mut out = Vec::new();
        let mut stack = vec![e];
        while let Some(e) = stack.pop() {
            match &e.kind {
                ExprKind::Paren(x) => stack.push(x),
                ExprKind::Binary {
                    op: BinaryOp::Or,
                    left,
                    right,
                    ..
                } => {
                    stack.push(right);
                    stack.push(left);
                }
                ExprKind::Binary {
                    op: BinaryOp::Eq | BinaryOp::StrictEq,
                    left,
                    right,
                    ..
                } => {
                    let (s, l) = if is_label(right) && !is_label(left) {
                        (left, right)
                    } else if is_label(left) && !is_label(right) {
                        (right, left)
                    } else {
                        return None;
                    };
                    if !simple_subject(s) {
                        return None;
                    }
                    let s = src(s);
                    match &subject {
                        Some(x) if *x != s => return None,
                        None => subject = Some(s),
                        _ => {}
                    }
                    out.push(src(l));
                }
                _ => return None,
            }
        }
        Some(out)
    };
    // (labels, body), then the `else` body.
    let mut arms: Vec<(Vec<String>, &Body)> = Vec::new();
    let mut otherwise: Option<&Body> = None;
    let mut cur = first;
    loop {
        arms.push((labels_of(&cur.cond)?, &cur.then_body));
        match cur.else_branch.as_deref().map(|e| &e.kind) {
            Some(ElseKind::If(next)) => cur = next,
            Some(ElseKind::Else(b)) => {
                otherwise = Some(b);
                break;
            }
            None => break,
        }
    }
    if arms.len() < 2 {
        return None;
    }
    let subject = subject?;
    let bodies = arms.iter().map(|(_, b)| *b).chain(otherwise);
    // A `break` would leave the switch instead of the enclosing loop.
    for b in bodies.clone() {
        let nodes: Vec<Node<'_>> = match b {
            Body::Block(bl) => bl.statements.iter().map(Node::Stmt).collect(),
            Body::Single(s) => vec![Node::Stmt(s)],
            Body::Empty(_) => Vec::new(),
        };
        let mut breaks = false;
        for n in nodes {
            let mut loops = 0usize;
            let mut f = |m: Node<'_>, enter: bool| {
                let looping = matches!(
                    m,
                    Node::Stmt(Stmt {
                        kind: StmtKind::While(_)
                            | StmtKind::DoWhile(_)
                            | StmtKind::For(_)
                            | StmtKind::ForIn(_)
                            | StmtKind::ForIt(_)
                            | StmtKind::Switch(_),
                        ..
                    })
                );
                if looping {
                    if enter { loops += 1 } else { loops -= 1 }
                }
                if enter
                    && loops == 0
                    && matches!(
                        m,
                        Node::Stmt(Stmt {
                            kind: StmtKind::Break,
                            ..
                        })
                    )
                {
                    breaks = true;
                }
                !matches!(
                    m,
                    Node::Expr(Expr {
                        kind: ExprKind::Function(_) | ExprKind::Lambda(_),
                        ..
                    })
                )
            };
            if let Node::Stmt(s) = n {
                walk(std::slice::from_ref(s), &mut f);
            }
        }
        if breaks {
            return None;
        }
    }
    let (ss, se) = cx.local(st.span);
    let indent = indent_at(text, ss);
    let unit = indent_unit(text);
    let semi = if semicolons(text) { ";" } else { "" };
    let body_text = |b: &Body| -> (String, bool) {
        let (stmts, inner): (Vec<&Stmt>, Option<(usize, usize)>) = match b {
            Body::Block(bl) => {
                let (s, e) = cx.local(bl.span);
                (bl.statements.iter().collect(), Some((s + 1, e - 1)))
            }
            Body::Single(s) => {
                let (a, b) = cx.local(s.span);
                (vec![&**s], Some((a, b)))
            }
            Body::Empty(_) => (Vec::new(), None),
        };
        let ends = stmts.last().is_some_and(|s| {
            matches!(
                s.kind,
                StmtKind::Return(_) | StmtKind::Break | StmtKind::Continue
            )
        });
        let t = inner.map_or(String::new(), |(s, e)| {
            let raw = &text[s..e.max(s)];
            let raw = raw.trim_matches(['\n', '\r']);
            reindent(raw, &format!("{indent}{unit}{unit}"))
        });
        (t, ends)
    };
    let mut out = format!("switch ({subject}) {{\n");
    for (labels, b) in &arms {
        for l in labels {
            out.push_str(&format!("{indent}{unit}case {l}:\n"));
        }
        let (t, ends) = body_text(b);
        if !t.trim().is_empty() {
            out.push_str(&t);
            out.push('\n');
        }
        if !ends {
            out.push_str(&format!("{indent}{unit}{unit}break{semi}\n"));
        }
    }
    if let Some(b) = otherwise {
        out.push_str(&format!("{indent}{unit}default:\n"));
        let (t, _) = body_text(b);
        if !t.trim().is_empty() {
            out.push_str(&t);
            out.push('\n');
        }
    }
    out.push_str(&format!("{indent}}}"));
    Some(action(
        format!("Convert to `switch ({subject})`"),
        CodeActionKind::REFACTOR_REWRITE,
        cx.path,
        vec![cx.edit(ss, se, out)],
        None,
        false,
    ))
}
