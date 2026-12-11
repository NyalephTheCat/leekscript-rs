//! Navigation: workspace symbols, type definition, implementations, call hierarchy, document
//! highlights, document links, folding ranges and selection ranges.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use leekscript_analysis::{ClassId, Type};
use leekscript_syntax::ast::{MemberKind, StmtKind};
use leekscript_syntax::token::{Keyword, TokenKind};
use leekscript_syntax::{ParseOptions, Span, Version};
use lsp_types as lsp;
use lsp_types::{
    CallHierarchyIncomingCall, CallHierarchyItem, CallHierarchyOutgoingCall, DocumentHighlight,
    DocumentHighlightKind, DocumentLink, FoldingRange, FoldingRangeKind, Location, Position, Range,
    SelectionRange, SymbolKind,
};

use crate::actions::is_assigned;
use crate::docs;
use crate::index::{Sym, class_of_type, declares};
use crate::lines::LineMap;
use crate::program::Analysed;
use crate::uri::path_to_uri;
use crate::walk::{Node, walk};
use crate::workspace::{Entry, Workspace};

/// The combined offset of a position in a file of a program.
fn offset(e: &Entry, file: usize, pos: Position) -> usize {
    let f = &e.prog.files[file];
    e.prog.global_offset(file, f.lines.offset(&f.text, pos))
}

fn location(p: &Analysed, span: Span) -> Location {
    let (file, range) = p.span_range(span);
    Location::new(path_to_uri(&p.files[file].path), range)
}

/// The symbol at a position, in the first program containing the file.
fn sym_at(ws: &mut Workspace, path: &Path, pos: Position) -> Option<(PathBuf, Sym)> {
    for (e, fi) in ws.programs_of(path) {
        if let Some(o) = e.prog.index.occ_at(offset(e, fi, pos)) {
            return Some((e.prog.root.clone(), o.sym.clone()));
        }
    }
    None
}

/// Whether `query`'s characters appear in order in `name` (case aside).
pub fn fuzzy(name: &str, query: &str) -> bool {
    let mut chars = name.chars().flat_map(char::to_lowercase);
    query
        .chars()
        .flat_map(char::to_lowercase)
        .all(|q| chars.any(|c| c == q))
}

/// `workspace/symbol`: the functions, classes (with their members), globals and top-level
/// variables of every source file of the workspace whose name matches `query`.
#[allow(deprecated)] // `SymbolInformation::deprecated` must be written.
pub fn workspace_symbols(ws: &mut Workspace, query: &str) -> Vec<lsp::SymbolInformation> {
    let mut roots: Vec<PathBuf> = ws.folders.clone();
    for d in ws.docs.keys() {
        if !roots.iter().any(|r| d.starts_with(r))
            && let Some(parent) = d.parent()
        {
            roots.push(parent.to_path_buf());
        }
    }
    let mut files: Vec<PathBuf> = roots.iter().flat_map(|r| ws.project_files(r)).collect();
    files.sort();
    files.dedup();
    let mut out = Vec::new();
    for path in files {
        let Some(text) = ws.read(&path) else { continue };
        let version = ws
            .project_of(&path)
            .config
            .language_version()
            .unwrap_or(ws.settings.version);
        let parsed = leekscript_syntax::parse(&text, &ParseOptions::new(version));
        let lines = LineMap::new(&text);
        let uri = path_to_uri(&path);
        let mut push = |name: &str, kind: SymbolKind, span: Span, container: Option<&str>| {
            if name.is_empty() || !fuzzy(name, query) {
                return;
            }
            out.push(lsp::SymbolInformation {
                name: name.to_string(),
                kind,
                tags: None,
                deprecated: None,
                location: Location::new(
                    uri.clone(),
                    lines.range(&text, span.start as usize, span.end as usize),
                ),
                container_name: container.map(str::to_string),
            });
        };
        for s in &parsed.program.statements {
            let s = match &s.kind {
                StmtKind::Export(leekscript_syntax::ast::ExportDecl::Decl(d)) => &**d,
                _ => s,
            };
            match &s.kind {
                StmtKind::Function(f) => {
                    push(&f.name.name, SymbolKind::FUNCTION, f.name.span, None)
                }
                StmtKind::Class(c) => {
                    push(&c.name.name, SymbolKind::CLASS, c.name.span, None);
                    for m in &c.members {
                        match &m.kind {
                            MemberKind::Field { name, .. } => {
                                push(&name.name, SymbolKind::FIELD, name.span, Some(&c.name.name))
                            }
                            MemberKind::Method { name, .. } => push(
                                &name.name,
                                SymbolKind::METHOD,
                                name.span,
                                Some(&c.name.name),
                            ),
                            MemberKind::Constructor { .. } => {}
                        }
                    }
                }
                StmtKind::Global(g) => {
                    for i in &g.items {
                        push(&i.name.name, SymbolKind::VARIABLE, i.name.span, None);
                    }
                }
                StmtKind::Var(v) => {
                    for i in &v.items {
                        push(&i.name.name, SymbolKind::VARIABLE, i.name.span, None);
                    }
                }
                _ => {}
            }
        }
        if out.len() > 2000 {
            break;
        }
    }
    out
}

/// The user classes of a type (members of unions, elements of containers).
fn classes_of(t: &Type, out: &mut Vec<ClassId>) {
    if let Some((c, _)) = class_of_type(t) {
        out.push(c);
        return;
    }
    match t {
        Type::Union(ts) => ts.iter().for_each(|t| classes_of(t, out)),
        Type::Array(e) | Type::Set(e) | Type::Interval(e) => classes_of(e, out),
        Type::Map(k, v) => {
            classes_of(k, out);
            classes_of(v, out);
        }
        _ => {}
    }
}

/// The type of the symbol of an occurrence (a class: its instances).
fn occ_type(p: &Analysed, o: &crate::index::Occ) -> Option<Type> {
    match &o.sym {
        Sym::Class(c) => Some(Type::Instance(*c)),
        Sym::Local(v) => {
            o.ty.clone()
                .filter(|t| !t.is_any())
                .or(p.index.var_types.get(v).cloned())
        }
        Sym::Global(g) => {
            o.ty.clone()
                .filter(|t| !t.is_any())
                .or(p.index.global_types.get(g).cloned())
        }
        Sym::Member(c, name) => {
            let k = &p.analysis.classes[*c];
            k.fields
                .iter()
                .chain(&k.static_fields)
                .find(|f| &f.name == name)
                .and_then(|f| f.declared.clone())
                .or_else(|| {
                    k.methods
                        .iter()
                        .chain(&k.static_methods)
                        .find(|m| &m.name == name)
                        .map(|m| p.analysis.funcs[m.func].ret.clone())
                })
                .or(o.ty.clone())
        }
        Sym::Function(name) => p
            .analysis
            .function_names
            .get(name)
            .map(|&f| p.analysis.funcs[f].ret.clone()),
        _ => o.ty.clone(),
    }
}

/// `textDocument/typeDefinition`: the classes of the type of the symbol at a position.
pub fn type_definition(ws: &mut Workspace, path: &Path, pos: Position) -> Vec<Location> {
    for (e, fi) in ws.programs_of(path) {
        let p = &e.prog;
        let Some(o) = p.index.occ_at(offset(e, fi, pos)) else {
            continue;
        };
        let ty = occ_type(p, o);
        let mut classes = Vec::new();
        if let Some(t) = ty {
            classes_of(&t, &mut classes);
        }
        classes.dedup();
        let locs: Vec<Location> = classes
            .into_iter()
            .flat_map(|c| {
                let sym = Sym::Class(c);
                p.index
                    .decls(&sym)
                    .map(|d| location(p, d.span))
                    .collect::<Vec<_>>()
            })
            .collect();
        if !locs.is_empty() {
            return locs;
        }
    }
    Vec::new()
}

/// `textDocument/implementation`: for a method, its overrides in the subclasses; for a class,
/// its subclasses.
pub fn implementations(ws: &mut Workspace, path: &Path, pos: Position) -> Vec<Location> {
    let mut out: Vec<Location> = Vec::new();
    for (e, fi) in ws.programs_of(path) {
        let p = &e.prog;
        let a = &p.analysis;
        let Some(o) = p.index.occ_at(offset(e, fi, pos)) else {
            continue;
        };
        let (base, member) = match &o.sym {
            Sym::Member(c, n) => (*c, Some(n.clone())),
            Sym::Class(c) => (*c, None),
            _ => continue,
        };
        for k in (0..a.classes.len()).filter(|&k| k != base && a.class_chain(k).contains(&base)) {
            let sym = match &member {
                Some(n) if declares(a, k, n) => Sym::Member(k, n.clone()),
                Some(_) => continue,
                None => Sym::Class(k),
            };
            for d in p.index.decls(&sym) {
                let l = location(p, d.span);
                if !out.contains(&l) {
                    out.push(l);
                }
            }
        }
    }
    out
}

/// `textDocument/documentHighlight`: the occurrences of the symbol at a position in its file;
/// declarations and assigned occurrences are writes.
pub fn document_highlights(
    ws: &mut Workspace,
    path: &Path,
    pos: Position,
) -> Vec<DocumentHighlight> {
    let Some((e, fi)) = ws.programs_of(path).into_iter().next() else {
        return Vec::new();
    };
    let p = &e.prog;
    let Some(o) = p.index.occ_at(offset(e, fi, pos)) else {
        return Vec::new();
    };
    let f = &p.files[fi];
    let mut out = Vec::new();
    for r in p.index.refs(&o.sym) {
        let (file, start) = p.locate(r.span.start as usize);
        if file != fi {
            continue;
        }
        let end = start + (r.span.end - r.span.start) as usize;
        let write = r.decl || is_assigned(&f.text, start, end);
        out.push(DocumentHighlight {
            range: f.lines.range(&f.text, start, end),
            kind: Some(if write {
                DocumentHighlightKind::WRITE
            } else {
                DocumentHighlightKind::READ
            }),
        });
    }
    out
}

/// `textDocument/documentLink`: the paths of `include("…")` (lexically, so that they work
/// in files with errors).
pub fn document_links(ws: &mut Workspace, path: &Path) -> Vec<DocumentLink> {
    let Some(text) = ws.read(path) else {
        return Vec::new();
    };
    let root = ws.project_of(path).root;
    let lines = LineMap::new(&text);
    let lexed = leekscript_syntax::lexer::lex(&text, Version::V4);
    let mut out = Vec::new();
    for w in lexed.tokens.windows(3) {
        if w[0].kind == TokenKind::Keyword(Keyword::Include)
            && w[1].kind == TokenKind::LParen
            && w[2].kind == TokenKind::Str
            && w[2].text.len() >= 2
        {
            let raw = &w[2].text[1..w[2].text.len() - 1];
            let Some(target) = crate::workspace::resolve_include(&root, path, raw) else {
                continue;
            };
            let (s, e) = (w[2].span.start as usize + 1, w[2].span.end as usize - 1);
            out.push(DocumentLink {
                range: lines.range(&text, s, e),
                target: Some(path_to_uri(&target)),
                tooltip: Some(crate::program::name_of(&root, &target)),
                data: None,
            });
        }
    }
    out
}

/// `textDocument/foldingRange`: braces spanning lines, comment blocks and runs of line
/// comments, runs of `include`s, and `// region` … `// endregion` (also `#region`).
pub fn folding_ranges(ws: &mut Workspace, path: &Path) -> Vec<FoldingRange> {
    let Some(text) = ws.read(path) else {
        return Vec::new();
    };
    let lines = LineMap::new(&text);
    let line = |o: usize| lines.position(&text, o).line;
    let lexed = leekscript_syntax::lexer::lex(&text, Version::V4);
    let mut out = Vec::new();
    let mut range = |start: u32, end: u32, kind: Option<FoldingRangeKind>| {
        if end > start {
            out.push(FoldingRange {
                start_line: start,
                start_character: None,
                end_line: end,
                end_character: None,
                kind,
                collapsed_text: None,
            });
        }
    };
    // Braces (and multi-line brackets): the closing line stays visible.
    let mut stack: Vec<(TokenKind, usize)> = Vec::new();
    for t in lexed.tokens.iter().filter(|t| !t.synthetic) {
        match t.kind {
            TokenKind::LBrace | TokenKind::LParen => stack.push((t.kind, t.span.start as usize)),
            TokenKind::RBrace | TokenKind::RParen => {
                let open = if t.kind == TokenKind::RBrace {
                    TokenKind::LBrace
                } else {
                    TokenKind::LParen
                };
                if let Some(i) = stack.iter().rposition(|(k, _)| *k == open) {
                    let (_, s) = stack[i];
                    stack.truncate(i);
                    let (a, b) = (line(s), line(t.span.start as usize));
                    range(a, b.saturating_sub(1), None);
                }
            }
            _ => {}
        }
    }
    // Comments: blocks, runs of line comments, regions.
    let mut regions: Vec<u32> = Vec::new();
    let mut run: Option<(u32, u32)> = None;
    for c in &lexed.comments {
        let (s, e) = (c.span.start as usize, c.span.end as usize);
        let body = &text[s..e];
        let (a, b) = (line(s), line(e));
        let marker = body
            .trim_start_matches('/')
            .trim_start()
            .trim_start_matches('#')
            .to_lowercase();
        if body.starts_with("//") && marker.starts_with("region") {
            regions.push(a);
            continue;
        }
        if body.starts_with("//") && marker.starts_with("endregion") {
            if let Some(r) = regions.pop() {
                range(r, a, Some(FoldingRangeKind::Region));
            }
            continue;
        }
        if body.starts_with("/*") {
            range(a, b, Some(FoldingRangeKind::Comment));
            continue;
        }
        // A line comment alone on its line extends the run of the previous line.
        let alone = text[..s]
            .rsplit('\n')
            .next()
            .is_some_and(|l| l.trim().is_empty());
        match run {
            Some((rs, re)) if alone && a == re + 1 => run = Some((rs, a)),
            _ => {
                if let Some((rs, re)) = run.take() {
                    range(rs, re, Some(FoldingRangeKind::Comment));
                }
                if alone {
                    run = Some((a, a));
                }
            }
        }
    }
    if let Some((rs, re)) = run {
        range(rs, re, Some(FoldingRangeKind::Comment));
    }
    // Runs of includes.
    let mut inc: Option<(u32, u32)> = None;
    for t in lexed
        .tokens
        .iter()
        .filter(|t| t.kind == TokenKind::Keyword(Keyword::Include))
    {
        let l = line(t.span.start as usize);
        match inc {
            Some((s, e)) if l == e + 1 => inc = Some((s, l)),
            _ => {
                if let Some((s, e)) = inc.take() {
                    range(s, e, Some(FoldingRangeKind::Imports));
                }
                inc = Some((l, l));
            }
        }
    }
    if let Some((s, e)) = inc {
        range(s, e, Some(FoldingRangeKind::Imports));
    }
    out.sort_by_key(|r| (r.start_line, std::cmp::Reverse(r.end_line)));
    out.dedup_by(|a, b| a.start_line == b.start_line && a.end_line == b.end_line);
    out
}

/// `textDocument/selectionRange`: for each position, the nested syntax ranges around it (the
/// name, the expressions, statements, block contents and blocks, the file).
pub fn selection_ranges(
    ws: &mut Workspace,
    path: &Path,
    positions: &[Position],
) -> Vec<SelectionRange> {
    let text = ws.read(path).unwrap_or_default();
    let programs = ws.programs_of(path);
    let entry = programs.into_iter().next();
    let lines = LineMap::new(&text);
    positions
        .iter()
        .map(|&pos| {
            let at = lines.offset(&text, pos);
            // (start, end) file offsets, innermost first once sorted.
            let mut spans: Vec<(usize, usize)> = Vec::new();
            // The word under the cursor.
            let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
            let ws_ = text[..at]
                .char_indices()
                .rev()
                .take_while(|(_, c)| is_word(*c))
                .last()
                .map_or(at, |(i, _)| i);
            let we = text[at..]
                .char_indices()
                .find(|(_, c)| !is_word(*c))
                .map_or(text.len(), |(i, _)| at + i);
            if we > ws_ {
                spans.push((ws_, we));
            }
            if let Some((e, fi)) = entry {
                let p = &e.prog;
                let f = &p.files[fi];
                let g = f.start + at.min(f.text.len());
                // The analysed text may be older than the editor's: only use it when equal.
                if f.text == text {
                    let stmts: Vec<_> = p
                        .ast
                        .statements
                        .iter()
                        .filter(|s| p.locate(s.span.start as usize).0 == fi)
                        .collect();
                    for s in stmts {
                        walk(std::slice::from_ref(s), &mut |n, enter| {
                            if !enter {
                                return true;
                            }
                            let sp = n.span();
                            let (s, t) = (sp.start as usize, sp.end as usize);
                            if !(s <= g && g <= t) {
                                return false;
                            }
                            spans.push((s - f.start, t - f.start));
                            if let Node::Block(_) = n {
                                // The block's contents, without the braces.
                                let inner = &text[(s - f.start + 1).min(t - f.start)
                                    ..(t - f.start).saturating_sub(1).max(s - f.start + 1)];
                                let lead = inner.len() - inner.trim_start().len();
                                let trail = inner.len() - inner.trim_end().len();
                                let (is, ie) = (s - f.start + 1 + lead, t - f.start - 1 - trail);
                                if is < ie && is <= at && at <= ie {
                                    spans.push((is, ie));
                                }
                            }
                            true
                        });
                    }
                }
            }
            spans.push((0, text.len()));
            spans.sort_by_key(|&(s, e)| (e - s, std::cmp::Reverse(s)));
            spans.dedup();
            let mut chain: Option<SelectionRange> = None;
            let mut kept: Vec<(usize, usize)> = Vec::new();
            for &(s, e) in &spans {
                // Each range must contain the previous one.
                if let Some(&(ps, pe)) = kept.last()
                    && !(s <= ps && pe <= e)
                {
                    continue;
                }
                kept.push((s, e));
            }
            for &(s, e) in kept.iter().rev() {
                chain = Some(SelectionRange {
                    range: lines.range(&text, s, e),
                    parent: chain.map(Box::new),
                });
            }
            chain.unwrap_or(SelectionRange {
                range: Range::new(pos, pos),
                parent: None,
            })
        })
        .collect()
}

/// A call hierarchy item for a callable symbol (function, method, class for its
/// constructors), at its first declaration.
fn hierarchy_item(p: &Analysed, sym: &Sym) -> Option<CallHierarchyItem> {
    let a = &p.analysis;
    let decl = p.index.decls(sym).next()?;
    let (kind, name, detail) = match sym {
        Sym::Function(n) => {
            let sig = docs::signatures(p, None, sym).into_iter().next();
            (SymbolKind::FUNCTION, n.clone(), sig.map(|s| s.label()))
        }
        Sym::Member(c, n) => {
            let k = &a.classes[*c];
            if !k
                .methods
                .iter()
                .chain(&k.static_methods)
                .any(|m| &m.name == n)
            {
                return None;
            }
            (SymbolKind::METHOD, format!("{}.{n}", k.name), None)
        }
        Sym::Class(c) => (SymbolKind::CLASS, a.classes[*c].name.clone(), None),
        _ => return None,
    };
    let item = p
        .index
        .targets
        .iter()
        .find(|t| t.key == decl.span.start)
        .map_or(decl.span, |t| t.item);
    let (file, range) = p.span_range(item);
    let (_, sel) = p.span_range(decl.span);
    Some(CallHierarchyItem {
        name,
        kind,
        tags: None,
        detail,
        uri: path_to_uri(&p.files[file].path),
        range,
        selection_range: sel,
        data: None,
    })
}

/// `textDocument/prepareCallHierarchy`.
pub fn prepare_call_hierarchy(
    ws: &mut Workspace,
    path: &Path,
    pos: Position,
) -> Option<Vec<CallHierarchyItem>> {
    for (e, fi) in ws.programs_of(path) {
        let p = &e.prog;
        let Some(o) = p.index.occ_at(offset(e, fi, pos)) else {
            continue;
        };
        if let Some(item) = hierarchy_item(p, &o.sym) {
            return Some(vec![item]);
        }
    }
    None
}

/// Whether an occurrence is called: followed by `(` (or, for a class, preceded by `new`).
fn is_call(p: &Analysed, span: Span, sym: &Sym) -> bool {
    let (fi, start) = p.locate(span.start as usize);
    let text = &p.files[fi].text;
    let end = start + (span.end - span.start) as usize;
    let called = text
        .get(end..)
        .is_some_and(|t| t.trim_start().starts_with('('));
    match sym {
        Sym::Class(_) => called && text[..start].trim_end().ends_with("new"),
        _ => called,
    }
}

/// The callable whose body contains an offset: (its symbol, declaration key), innermost.
fn enclosing_callable(p: &Analysed, at: u32) -> Option<Sym> {
    let a = &p.analysis;
    let t = p
        .index
        .targets
        .iter()
        .filter(|t| t.func.is_some() && t.item.start <= at && at < t.item.end)
        .min_by_key(|t| t.item.end - t.item.start)?;
    let f = &a.funcs[t.func?];
    Some(match f.kind {
        leekscript_analysis::FuncKind::Method(c)
        | leekscript_analysis::FuncKind::StaticMethod(c) => Sym::Member(c, f.name.clone()),
        leekscript_analysis::FuncKind::Constructor(c) => Sym::Class(c),
        _ => Sym::Function(f.name.clone()),
    })
}

/// An item standing for the main block of a file.
fn main_item(p: &Analysed, file: usize) -> CallHierarchyItem {
    let f = &p.files[file];
    let range = f.lines.range(&f.text, 0, f.text.len());
    CallHierarchyItem {
        name: f
            .path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
        kind: SymbolKind::FILE,
        tags: None,
        detail: Some("main block".into()),
        uri: path_to_uri(&f.path),
        range,
        selection_range: Range::new(range.start, range.start),
        data: None,
    }
}

fn item_key(i: &CallHierarchyItem) -> (String, u32, u32) {
    (
        i.uri.as_str().to_string(),
        i.selection_range.start.line,
        i.selection_range.start.character,
    )
}

/// `callHierarchy/incomingCalls`: the callers of an item, with the call ranges.
pub fn incoming_calls(
    ws: &mut Workspace,
    item: &CallHierarchyItem,
) -> Vec<CallHierarchyIncomingCall> {
    let Some(path) = crate::uri::uri_to_path(&item.uri) else {
        return Vec::new();
    };
    let Some((root, sym)) = sym_at(ws, &path, item.selection_range.start) else {
        return Vec::new();
    };
    let mut calls: Vec<CallHierarchyIncomingCall> = Vec::new();
    let mut by_key: HashMap<(String, u32, u32), usize> = HashMap::new();
    let Some(e) = ws.programs.get(&root) else {
        return Vec::new();
    };
    let p = &e.prog;
    for r in p
        .index
        .refs(&sym)
        .filter(|r| !r.decl && is_call(p, r.span, &sym))
    {
        let from = enclosing_callable(p, r.span.start)
            .and_then(|s| hierarchy_item(p, &s))
            .unwrap_or_else(|| main_item(p, p.locate(r.span.start as usize).0));
        let range = p.span_range(r.span).1;
        let key = item_key(&from);
        // Ranges are in the caller's file: a call in another file than the caller's
        // declaration cannot happen (bodies are in one file).
        match by_key.get(&key) {
            Some(&i) => calls[i].from_ranges.push(range),
            None => {
                by_key.insert(key, calls.len());
                calls.push(CallHierarchyIncomingCall {
                    from,
                    from_ranges: vec![range],
                });
            }
        }
    }
    calls
}

/// `callHierarchy/outgoingCalls`: what an item calls (user functions, methods and
/// constructors), with the call ranges.
pub fn outgoing_calls(
    ws: &mut Workspace,
    item: &CallHierarchyItem,
) -> Vec<CallHierarchyOutgoingCall> {
    let Some(path) = crate::uri::uri_to_path(&item.uri) else {
        return Vec::new();
    };
    let Some((root, sym)) = sym_at(ws, &path, item.selection_range.start) else {
        return Vec::new();
    };
    let Some(e) = ws.programs.get(&root) else {
        return Vec::new();
    };
    let p = &e.prog;
    let Some(decl) = p.index.decls(&sym).next() else {
        return Vec::new();
    };
    // The bodies of the item: every declaration (overloads, constructors).
    let bodies: Vec<Span> = p
        .index
        .targets
        .iter()
        .filter(|t| t.func.is_some())
        .filter(|t| match &sym {
            Sym::Class(c) => {
                matches!(p.analysis.funcs[t.func.unwrap_or(0)].kind, leekscript_analysis::FuncKind::Constructor(k) if k == *c)
            }
            _ => p.index.decls(&sym).any(|d| d.span.start == t.key) || t.key == decl.span.start,
        })
        .map(|t| t.item)
        .collect();
    let mut calls: Vec<CallHierarchyOutgoingCall> = Vec::new();
    let mut by_key: HashMap<(String, u32, u32), usize> = HashMap::new();
    for o in p.index.occs.iter().filter(|o| {
        !o.decl
            && bodies
                .iter()
                .any(|b| b.start <= o.span.start && o.span.end <= b.end)
    }) {
        if !matches!(o.sym, Sym::Function(_) | Sym::Member(..) | Sym::Class(_))
            || !is_call(p, o.span, &o.sym)
        {
            continue;
        }
        let Some(to) = hierarchy_item(p, &o.sym) else {
            continue;
        };
        let range = p.span_range(o.span).1;
        let key = item_key(&to);
        match by_key.get(&key) {
            Some(&i) => calls[i].from_ranges.push(range),
            None => {
                by_key.insert(key, calls.len());
                calls.push(CallHierarchyOutgoingCall {
                    to,
                    from_ranges: vec![range],
                });
            }
        }
    }
    calls
}

/// A type hierarchy item for a user class, at its declaration.
fn type_item(p: &Analysed, c: ClassId) -> Option<lsp::TypeHierarchyItem> {
    let decl = p.index.decls(&Sym::Class(c)).next()?;
    let (file, selection) = p.span_range(decl.span);
    let range = p
        .index
        .targets
        .iter()
        .find(|t| t.key == decl.span.start)
        .map_or(selection, |t| p.span_range(t.item).1);
    let a = &p.analysis;
    Some(lsp::TypeHierarchyItem {
        name: a.classes[c].name.clone(),
        kind: SymbolKind::CLASS,
        tags: None,
        detail: a.classes[c]
            .parent
            .map(|k| format!("extends {}", a.classes[k].name))
            .or_else(|| {
                a.classes[c]
                    .builtin_parent
                    .as_ref()
                    .map(|b| format!("extends {b}"))
            }),
        uri: path_to_uri(&p.files[file].path),
        range,
        selection_range: selection,
        data: None,
    })
}

/// `textDocument/prepareTypeHierarchy`: the class at a position (its name, a use, or the class
/// of the variable there).
pub fn prepare_type_hierarchy(
    ws: &mut Workspace,
    path: &Path,
    pos: Position,
) -> Option<Vec<lsp::TypeHierarchyItem>> {
    for (e, fi) in ws.programs_of(path) {
        let p = &e.prog;
        let Some(o) = p.index.occ_at(offset(e, fi, pos)) else {
            continue;
        };
        let class = match &o.sym {
            Sym::Class(c) => Some(*c),
            Sym::Member(c, _) => Some(*c),
            _ => occ_type(p, o).and_then(|t| {
                let mut v = Vec::new();
                classes_of(&t, &mut v);
                v.first().copied()
            }),
        };
        if let Some(item) = class.and_then(|c| type_item(p, c)) {
            return Some(vec![item]);
        }
    }
    None
}

/// The class of a type hierarchy item, in the first program containing its file.
fn item_class(ws: &mut Workspace, item: &lsp::TypeHierarchyItem) -> Option<(PathBuf, ClassId)> {
    let path = crate::uri::uri_to_path(&item.uri)?;
    match sym_at(ws, &path, item.selection_range.start)? {
        (root, Sym::Class(c)) => Some((root, c)),
        _ => None,
    }
}

/// `typeHierarchy/supertypes`: the parent class.
pub fn supertypes(
    ws: &mut Workspace,
    item: &lsp::TypeHierarchyItem,
) -> Vec<lsp::TypeHierarchyItem> {
    let Some((root, c)) = item_class(ws, item) else {
        return Vec::new();
    };
    let Some(e) = ws.programs.get(&root) else {
        return Vec::new();
    };
    let p = &e.prog;
    p.analysis.classes[c]
        .parent
        .and_then(|k| type_item(p, k))
        .into_iter()
        .collect()
}

/// `typeHierarchy/subtypes`: the direct subclasses.
pub fn subtypes(ws: &mut Workspace, item: &lsp::TypeHierarchyItem) -> Vec<lsp::TypeHierarchyItem> {
    let Some((root, c)) = item_class(ws, item) else {
        return Vec::new();
    };
    let Some(e) = ws.programs.get(&root) else {
        return Vec::new();
    };
    let p = &e.prog;
    (0..p.analysis.classes.len())
        .filter(|&k| p.analysis.classes[k].parent == Some(c))
        .filter_map(|k| type_item(p, k))
        .collect()
}
