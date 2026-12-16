//! Editor-only diagnostics, beyond the official compiler's: unused declarations (outside strict
//! mode, where the compiler reports them itself, and classes and parameters always), unused
//! includes, unreachable code, names hiding a global, documentation `@param`s that do not match
//! the parameters, and circular includes. `lsc check` does not report them.

use std::collections::{HashMap, HashSet};

use leekscript_analysis::{FuncKind, VarKind};
use leekscript_syntax::Span;
use leekscript_syntax::ast::{Body, ElseKind, Expr, ExprKind, Stmt, StmtKind};
use lsp_types::DiagnosticSeverity;

use crate::index::Sym;
use crate::walk::{Node, walk};
use crate::workspace::Entry;

/// Codes of the editor's own diagnostics.
pub mod code {
    /// A declaration nothing uses (also the official code, outside strict mode).
    pub const UNUSED_VARIABLE: &str = "UNUSED_VARIABLE";
    /// A function nothing calls (also the official code, outside strict mode).
    pub const UNUSED_FUNCTION: &str = "UNUSED_FUNCTION";
    /// A function parameter its body never reads.
    pub const UNUSED_PARAMETER: &str = "UNUSED_PARAMETER";
    /// A class nothing refers to.
    pub const UNUSED_CLASS: &str = "UNUSED_CLASS";
    /// Statements after one that always jumps away.
    pub const UNREACHABLE_CODE: &str = "UNREACHABLE_CODE";
    /// A local or parameter with the name of a global, function or class.
    pub const SHADOWED_NAME: &str = "SHADOWED_NAME";
    /// A documented `@param` that is not a parameter.
    pub const DOC_UNKNOWN_PARAM: &str = "DOC_UNKNOWN_PARAM";
    /// A parameter missing from a documentation that documents others.
    pub const DOC_MISSING_PARAM: &str = "DOC_MISSING_PARAM";
    /// An include that leads back to its own file.
    pub const CIRCULAR_INCLUDE: &str = "CIRCULAR_INCLUDE";
    /// A call of a costly host function in a loop.
    pub const COSTLY_CALL_IN_LOOP: &str = "COSTLY_CALL_IN_LOOP";
    /// lsx: an imported name the file does not use.
    pub const UNUSED_IMPORT: &str = "UNUSED_IMPORT";
    /// lsx: a name another module declares, used without importing it.
    pub const NOT_IMPORTED: &str = "NOT_IMPORTED";
}

/// Host functions from this fixed cost on are flagged in loops ([`code::COSTLY_CALL_IN_LOOP`]).
pub const COSTLY_CALL: i64 = 1000;

/// An editor diagnostic of a program.
#[derive(Debug, Clone, PartialEq)]
pub struct Lint {
    /// File index in the program.
    pub file: usize,
    /// Byte range in that file.
    pub start: usize,
    /// End of the byte range.
    pub end: usize,
    /// Severity.
    pub severity: DiagnosticSeverity,
    /// Code (see [`code`]).
    pub code: &'static str,
    /// Message.
    pub message: String,
    /// Shown faded (`Unnecessary` tag).
    pub unnecessary: bool,
    /// Reported only when every program containing the file reports it (unused things: a
    /// library file is used by some of its programs).
    pub all_programs: bool,
}

/// The editor diagnostics of a program.
pub fn lints(e: &Entry) -> Vec<Lint> {
    let p = &e.prog;
    if p.parse_error {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut push = |span: Span, severity, code, message: String, unnecessary, all_programs| {
        let (file, start) = p.locate(span.start as usize);
        out.push(Lint {
            file,
            start,
            end: start + (span.end - span.start) as usize,
            severity,
            code,
            message,
            unnecessary,
            all_programs,
        });
    };
    let a = &p.analysis;

    // Unused includes.
    for (file, s, t) in crate::actions::unused_includes(e) {
        let base = p.files[file].start as u32;
        push(
            Span {
                start: base + s as u32,
                end: base + t as u32,
            },
            DiagnosticSeverity::HINT,
            crate::actions::UNUSED_INCLUDE,
            "Unused include: nothing it declares is used".into(),
            true,
            true,
        );
    }

    // Unused declarations.
    let mut referenced: HashSet<&Sym> = HashSet::new();
    for o in p.index.occs.iter().filter(|o| !o.decl) {
        referenced.insert(&o.sym);
    }
    // A program whose root only declares things is a library: what it declares at the top
    // level is for others.
    let root_runs = p.ast.statements.iter().any(|s| {
        p.locate(s.span.start as usize).0 == 0
            && !matches!(
                s.kind,
                StmtKind::Function(_)
                    | StmtKind::Class(_)
                    | StmtKind::Include(_)
                    | StmtKind::Empty
                    | StmtKind::Global(_)
            )
    });
    let mut seen: HashSet<&Sym> = HashSet::new();
    for o in p.index.occs.iter().filter(|o| o.decl) {
        if referenced.contains(&o.sym) || !seen.insert(&o.sym) {
            continue;
        }
        let name = p.text_of(o.span);
        if name.starts_with('_') {
            continue;
        }
        let hint = |code, what: &str| (code, format!("{what} `{name}` is never used"));
        let found = match &o.sym {
            Sym::Local(v) => {
                let info = &a.vars[*v];
                match info.kind {
                    VarKind::Local if !p.strict => Some(hint(code::UNUSED_VARIABLE, "Variable")),
                    VarKind::Param
                        if a.funcs[info.func].kind == FuncKind::Named
                            && !a.funcs[info.func].annotations.iter().any(|x| x == "unused") =>
                    {
                        Some(hint(code::UNUSED_PARAMETER, "Parameter"))
                    }
                    _ => None,
                }
            }
            Sym::Global(_) if root_runs && !p.strict => Some(hint(code::UNUSED_VARIABLE, "Global")),
            Sym::Function(f) if root_runs && !p.strict => {
                let annotated = a
                    .function_names
                    .get(f)
                    .is_some_and(|&id| a.funcs[id].annotations.iter().any(|x| x == "unused"));
                (!annotated).then(|| hint(code::UNUSED_FUNCTION, "Function"))
            }
            Sym::Class(_) if root_runs => Some(hint(code::UNUSED_CLASS, "Class")),
            _ => None,
        };
        if let Some((code, message)) = found {
            push(o.span, DiagnosticSeverity::HINT, code, message, true, true);
        }
    }

    // Names hiding another: a parameter named like a global or function, a local or parameter
    // named like a class, an enclosing function's local, or a field of the method's class
    // (constructor parameters aside). The official compiler rejects the other cases.
    let rejected: HashSet<(usize, usize)> =
        p.diagnostics.iter().map(|d| (d.file, d.start)).collect();
    let globals: HashSet<&str> = a.globals.iter().map(|g| g.name.as_str()).collect();
    for l in &p.index.locals {
        let info = &a.vars[l.var];
        let name = info.name.as_str();
        if name.starts_with('_')
            || name == "this"
            || rejected.contains(&p.locate(l.decl.start as usize))
        {
            continue;
        }
        let param = info.kind == VarKind::Param;
        let func = &a.funcs[info.func];
        let outer = p.index.locals.iter().find(|m| {
            m.var != l.var
                && m.name == l.name
                && m.scope.start <= l.decl.start
                && l.decl.end <= m.scope.end
                && a.vars[m.var].func != info.func
        });
        let field = p.index.class_at(l.decl.start as usize).filter(|&c| {
            !matches!(func.kind, FuncKind::Constructor(_))
                && a.class_chain(c).iter().any(|&k| {
                    let k = &a.classes[k];
                    k.fields
                        .iter()
                        .chain(&k.static_fields)
                        .any(|f| f.name == name)
                })
        });
        let what = if outer.is_some() {
            format!("the variable `{name}` of the enclosing function")
        } else if let Some(c) = field {
            format!("the field `{}.{name}`", a.classes[c].name)
        } else if param && globals.contains(name) {
            format!("the global `{name}`")
        } else if param && a.function_names.contains_key(name) {
            format!("the function `{name}`")
        } else if a.class_names.contains_key(name) {
            format!("the class `{name}`")
        } else {
            continue;
        };
        push(
            l.decl,
            DiagnosticSeverity::WARNING,
            code::SHADOWED_NAME,
            format!("`{name}` hides {what}"),
            false,
            false,
        );
    }

    // Costly host functions called in loops (the loop's own function: not in a function or
    // lambda declared in the loop).
    if let Some(m) = e.manifest.as_deref() {
        let mut depth: Vec<u32> = vec![0];
        let mut hits: Vec<(Span, String, i64)> = Vec::new();
        walk(&p.ast.statements, &mut |n, enter| {
            let boundary = match n {
                Node::Member(_) => true,
                Node::Stmt(s) => matches!(s.kind, StmtKind::Function(_)),
                Node::Expr(x) => matches!(x.kind, ExprKind::Function(_) | ExprKind::Lambda(_)),
                _ => false,
            };
            if boundary {
                if enter {
                    depth.push(0);
                } else {
                    depth.pop();
                }
            }
            let is_loop = matches!(
                n,
                Node::Stmt(s) if matches!(
                    s.kind,
                    StmtKind::While(_)
                        | StmtKind::DoWhile(_)
                        | StmtKind::For(_)
                        | StmtKind::ForIn(_)
                        | StmtKind::ForIt(_)
                )
            );
            if is_loop && let Some(d) = depth.last_mut() {
                if enter {
                    *d += 1;
                } else {
                    *d = d.saturating_sub(1);
                }
            }
            if enter
                && depth.last().is_some_and(|d| *d > 0)
                && let Node::Expr(x) = n
                && let ExprKind::Call { callee, .. } = &x.kind
                && let ExprKind::Ident(name) = &callee.kind
                && matches!(
                    p.index.occ_at(callee.span.start as usize).map(|o| &o.sym),
                    Some(Sym::System(_))
                )
                && let Some(f) = m.functions.iter().find(|f| &f.name == name)
                && f.cost >= COSTLY_CALL
            {
                hits.push((callee.span, name.clone(), f.cost));
            }
            true
        });
        for (span, name, cost) in hits {
            push(
                span,
                DiagnosticSeverity::INFORMATION,
                code::COSTLY_CALL_IN_LOOP,
                format!("`{name}` costs {cost} operations per call, here in a loop"),
                false,
                false,
            );
        }
    }

    // Unreachable code.
    let mut unreachable = Vec::new();
    walk(&p.ast.statements, &mut |n, enter| {
        if enter {
            match n {
                Node::Block(b) => unreachable_in(&b.statements, &mut unreachable),
                Node::Clause(c) => unreachable_in(&c.body, &mut unreachable),
                _ => {}
            }
        }
        true
    });
    unreachable_in(&p.ast.statements, &mut unreachable);
    for span in unreachable {
        push(
            span,
            DiagnosticSeverity::HINT,
            code::UNREACHABLE_CODE,
            "Unreachable code".into(),
            true,
            false,
        );
    }

    // Documentation `@param`s against the parameters.
    for t in &p.index.targets {
        let Some(f) = t.func else { continue };
        let Some(doc) = p.index.docs.get(&t.key) else {
            continue;
        };
        if doc.params.is_empty() {
            continue;
        }
        let params: Vec<&str> = a.funcs[f]
            .params
            .iter()
            .map(|&v| a.vars[v].name.as_str())
            .collect();
        let doc_span = p.doc_span(t.item);
        for d in &doc.params {
            for name in d.name.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                if params.contains(&name) {
                    continue;
                }
                let at = doc_span
                    .and_then(|s| find_param(p.text_of(s), name).map(|i| s.start + i as u32))
                    .map(|i| Span {
                        start: i,
                        end: i + name.len() as u32,
                    })
                    .or(doc_span);
                if let Some(at) = at {
                    push(
                        at,
                        DiagnosticSeverity::WARNING,
                        code::DOC_UNKNOWN_PARAM,
                        format!("`{name}` is not a parameter of this function"),
                        false,
                        false,
                    );
                }
            }
        }
        let documented: HashSet<&str> = doc
            .params
            .iter()
            .flat_map(|d| d.name.split(',').map(str::trim))
            .collect();
        for &v in &a.funcs[f].params {
            let name = a.vars[v].name.as_str();
            if documented.contains(name) || name.starts_with('_') {
                continue;
            }
            if let Some(d) = p.index.decls(&Sym::Local(v)).next() {
                push(
                    d.span,
                    DiagnosticSeverity::HINT,
                    code::DOC_MISSING_PARAM,
                    format!("Parameter `{name}` has no `@param` in the documentation"),
                    false,
                    false,
                );
            }
        }
    }

    if p.lsx {
        lsx_imports(e, &mut push);
    }

    // Circular includes.
    let includes = crate::actions::include_edges(e);
    let n = p.files.len();
    let mut edges = vec![Vec::new(); n];
    for &(from, _, to) in &includes {
        edges[from].push(to);
    }
    for &(from, span, to) in &includes {
        if let Some(path) = path_between(&edges, to, from) {
            let names: Vec<String> = std::iter::once(from)
                .chain(path)
                .map(|f| {
                    p.files[f]
                        .path
                        .file_name()
                        .map_or_else(String::new, |s| s.to_string_lossy().into_owned())
                })
                .collect();
            push(
                span,
                DiagnosticSeverity::WARNING,
                code::CIRCULAR_INCLUDE,
                format!("Circular include: {}", names.join(" → ")),
                false,
                false,
            );
        }
    }
    out
}

/// lsx: imports nothing uses, and names of other modules used without an import.
fn lsx_imports(
    e: &Entry,
    push: &mut impl FnMut(Span, DiagnosticSeverity, &'static str, String, bool, bool),
) {
    let p = &e.prog;
    let outlines: Vec<Option<crate::graph::Outline>> = p
        .files
        .iter()
        .map(|f| {
            (crate::program::is_lsx(&f.path) && f.path.starts_with(&e.project.root))
                .then(|| crate::graph::Outline::of(&f.text, leekscript_syntax::Version::V5, true))
        })
        .collect();
    let module = |o: &Option<crate::graph::Outline>| {
        o.as_ref()
            .is_some_and(|o| !o.imports.is_empty() || !o.exports.is_empty())
    };
    for (fi, outline) in outlines.iter().enumerate() {
        let Some(o) = outline else { continue };
        let f = &p.files[fi];
        let base = f.start as u32;
        let (lo, hi) = (base, base + f.text.len() as u32);
        let in_file: Vec<&crate::index::Occ> = p
            .index
            .occs
            .iter()
            .filter(|x| lo <= x.span.start && x.span.end <= hi)
            .collect();
        // Imports nothing uses.
        for i in &o.imports {
            let stmt = base + i.start as u32..base + i.end as u32;
            for (name, alias, range) in &i.names {
                let at = Span::new(
                    base as usize + range.start,
                    base as usize + range.start + name.len(),
                );
                let used = match alias {
                    // (an alias's uses are not in the index: by their text)
                    Some(a) => {
                        let mut words = f.text.match_indices(a.as_str()).filter(|(k, _)| {
                            let b = f.text.as_bytes();
                            let before = k.checked_sub(1).map(|j| b[j] as char);
                            let after = b.get(k + a.len()).map(|&c| c as char);
                            !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.')
                                && !after.is_some_and(|c| c.is_alphanumeric() || c == '_')
                        });
                        words.any(|(k, _)| !stmt.contains(&(base + k as u32)))
                    }
                    None => {
                        let Some(sym) = in_file
                            .iter()
                            .find(|x| x.span.start == at.start && !x.decl)
                            .map(|x| &x.sym)
                        else {
                            continue;
                        };
                        in_file
                            .iter()
                            .any(|x| &x.sym == sym && !stmt.contains(&x.span.start))
                    }
                };
                if !used {
                    let local = alias.as_deref().unwrap_or(name);
                    push(
                        at,
                        DiagnosticSeverity::HINT,
                        code::UNUSED_IMPORT,
                        format!("`{local}` is imported but not used"),
                        true,
                        false,
                    );
                }
            }
        }
        // Names of other modules, not imported.
        let mut visible: HashSet<&str> = o
            .symbols
            .iter()
            .filter(|s| s.container.is_none())
            .map(|s| s.name.as_str())
            .collect();
        for i in &o.imports {
            for (n, alias, _) in &i.names {
                visible.insert(alias.as_deref().unwrap_or(n));
            }
            if let Some(ns) = &i.namespace {
                visible.insert(ns);
            }
        }
        let mut reported = HashSet::new();
        for x in in_file.iter().filter(|x| !x.decl) {
            if !matches!(
                x.sym,
                Sym::Function(_) | Sym::Global(_) | Sym::Class(_) | Sym::Define(_)
            ) {
                continue;
            }
            let name = p.text_of(x.span);
            if visible.contains(name) || !reported.insert(x.span.start) {
                continue;
            }
            let Some(d) = p.index.decls(&x.sym).next() else {
                continue;
            };
            let g = p.locate(d.span.start as usize).0;
            if g == fi || !module(&outlines[g]) {
                continue;
            }
            let path = crate::lsxmod::module_path(&e.project.root, &f.path, &p.files[g].path);
            push(
                x.span,
                DiagnosticSeverity::WARNING,
                code::NOT_IMPORTED,
                format!("`{name}` is declared in the module \"{path}\": import it"),
                false,
                false,
            );
        }
    }
}

/// The files from `from` to `to` (both included) through include edges, if `to` is reachable.
fn path_between(edges: &[Vec<usize>], from: usize, to: usize) -> Option<Vec<usize>> {
    let mut prev: HashMap<usize, usize> = HashMap::new();
    let mut queue = std::collections::VecDeque::from([from]);
    let mut seen = vec![false; edges.len()];
    seen[from] = true;
    while let Some(x) = queue.pop_front() {
        if x == to {
            let mut path = vec![to];
            let mut cur = to;
            while let Some(&p) = prev.get(&cur) {
                path.push(p);
                cur = p;
            }
            path.reverse();
            return Some(path);
        }
        for &y in &edges[x] {
            if !std::mem::replace(&mut seen[y], true) {
                prev.insert(y, x);
                queue.push_back(y);
            }
        }
    }
    None
}

/// The offset of `name` after a `@param` (or `\param`, with a direction) in a comment.
fn find_param(text: &str, name: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = text[from..].find("param") {
        let at = from + i;
        from = at + 5;
        if !text[..at].ends_with(['@', '\\']) {
            continue;
        }
        let mut rest = &text[at + 5..];
        let mut skip = at + 5;
        if rest.starts_with('[') {
            let close = rest.find(']')? + 1;
            rest = &rest[close..];
            skip += close;
        }
        let trimmed = rest.trim_start();
        skip += rest.len() - trimmed.len();
        let word_end = trimmed
            .find(|c: char| c.is_whitespace())
            .unwrap_or(trimmed.len());
        let names = &trimmed[..word_end];
        let mut off = 0;
        for part in names.split(',') {
            if part == name {
                return Some(skip + off);
            }
            off += part.len() + 1;
        }
    }
    None
}

/// Whether a statement always leaves its block (return, break, continue, or a block or an
/// `if` / `else` whose branches all do).
fn always_jumps(s: &Stmt) -> bool {
    match &s.kind {
        StmtKind::Return(r) => !r.optional,
        StmtKind::Break | StmtKind::Continue => true,
        StmtKind::Block(b) => b.statements.iter().any(always_jumps),
        // `while (true)` without a `break` of its own never ends.
        StmtKind::While(w) => is_true(&w.cond) && !breaks(&w.body),
        StmtKind::DoWhile(w) => is_true(&w.cond) && !breaks(&w.body),
        StmtKind::If(i) => {
            let mut cur = i;
            loop {
                if !body_jumps(&cur.then_body) {
                    return false;
                }
                match cur.else_branch.as_deref().map(|e| &e.kind) {
                    None => return false,
                    Some(ElseKind::Else(b)) => return body_jumps(b),
                    Some(ElseKind::If(next)) => cur = next,
                }
            }
        }
        _ => false,
    }
}

fn is_true(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Bool(b) => *b,
        ExprKind::Paren(inner) => is_true(inner),
        _ => false,
    }
}

/// Whether a loop body has a `break` that leaves this loop (not a nested loop or switch).
fn breaks(b: &Body) -> bool {
    let stmts: &[Stmt] = match b {
        Body::Block(b) => &b.statements,
        Body::Single(s) => std::slice::from_ref(&**s),
        Body::Empty(_) => &[],
    };
    let mut found = false;
    walk(stmts, &mut |n, enter| {
        if !enter || found {
            return false;
        }
        match n {
            Node::Stmt(s) => match &s.kind {
                StmtKind::Break => {
                    found = true;
                    false
                }
                StmtKind::While(_)
                | StmtKind::DoWhile(_)
                | StmtKind::For(_)
                | StmtKind::ForIn(_)
                | StmtKind::ForIt(_)
                | StmtKind::Switch(_)
                | StmtKind::Function(_)
                | StmtKind::Class(_) => false,
                _ => true,
            },
            Node::Expr(e) => !matches!(e.kind, ExprKind::Function(_) | ExprKind::Lambda(_)),
            _ => true,
        }
    });
    found
}

fn body_jumps(b: &Body) -> bool {
    match b {
        Body::Block(b) => b.statements.iter().any(always_jumps),
        Body::Single(s) => always_jumps(s),
        Body::Empty(_) => false,
    }
}

/// The statements of a list that follow one that always jumps away (when that one is not a
/// plain jump: the official compiler rejects code after those).
fn unreachable_in(stmts: &[Stmt], out: &mut Vec<Span>) {
    let Some(k) = stmts.iter().position(always_jumps) else {
        return;
    };
    let plain = matches!(
        stmts[k].kind,
        StmtKind::Return(_) | StmtKind::Break | StmtKind::Continue
    );
    let rest: Vec<&Stmt> = stmts[k + 1..]
        .iter()
        .filter(|s| {
            !matches!(
                s.kind,
                StmtKind::Empty | StmtKind::Function(_) | StmtKind::Class(_)
            )
        })
        .collect();
    if plain || rest.is_empty() {
        return;
    }
    out.push(Span {
        start: rest[0].span.start,
        end: rest[rest.len() - 1].span.end,
    });
}
