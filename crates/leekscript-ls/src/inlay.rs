//! Inlay hints: inferred types of variables, parameter names at call sites, return types of
//! functions and lambdas without a declared one.

use std::path::Path;

use leekscript_analysis::{Analysis, FuncId, FuncKind, Type};
use leekscript_syntax::Span;
use leekscript_syntax::ast::*;
use lsp_types::{InlayHint, InlayHintKind, InlayHintLabel, Range};

use crate::index::Sym;
use crate::program::Analysed;
use crate::walk::{Node, walk};
use crate::workspace::Workspace;

/// Longest type shown (longer ones are cut with `…`).
const MAX_TYPE: usize = 48;

/// `textDocument/inlayHint`: the hints of a file inside `range`.
pub fn inlay_hints(ws: &mut Workspace, path: &Path, range: Range) -> Vec<InlayHint> {
    let settings = ws.settings.inlay;
    let manifest_names = |e: &crate::workspace::Entry, name: &str| -> Option<Vec<String>> {
        let v = e.prog.version.number() as u8;
        crate::docs::host_function(e.manifest.as_deref(), name, v)
            .map(|f| f.params.iter().map(|p| p.name.clone()).collect())
    };
    let Some((e, fi)) = ws.programs_of(path).into_iter().next() else {
        return Vec::new();
    };
    let p = &e.prog;
    let a = &p.analysis;
    let file = &p.files[fi];
    let (lo, hi) = (
        file.start + file.lines.offset(&file.text, range.start),
        file.start + file.lines.offset(&file.text, range.end),
    );
    let mut out: Vec<(usize, InlayHint)> = Vec::new();
    let mut hint = |at: u32, label: String, kind: InlayHintKind, (left, right): (bool, bool)| {
        let at = at as usize;
        if at < lo || at > hi {
            return;
        }
        out.push((
            at,
            InlayHint {
                position: p.span_range(Span::new(at, at)).1.start,
                label: InlayHintLabel::String(label),
                kind: Some(kind),
                text_edits: None,
                tooltip: None,
                padding_left: Some(left),
                padding_right: Some(right),
                data: None,
            },
        ));
    };
    let stmts: Vec<&Stmt> = p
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
            let span = n.span();
            if (span.end as usize) < lo || (span.start as usize) > hi {
                return false;
            }
            match n {
                Node::Stmt(s) => {
                    if settings.variable_types {
                        variable_types(p, s, &mut hint);
                    }
                    if settings.return_types
                        && let StmtKind::Function(f) = &s.kind
                        && f.ret.is_none()
                        && written(p, &f.name)
                        && let Some(id) = a.func_of(&**f)
                    {
                        let ty = inferred_return(p, id, Returns::Block(&f.body));
                        after_params(p, f.body.span.start, ty, &mut hint);
                    }
                }
                Node::Member(m) => {
                    if settings.return_types
                        && let MemberKind::Method {
                            ret: None,
                            guard: None,
                            body,
                            ..
                        } = &m.kind
                        && let Some(id) = a.func_of(m)
                    {
                        let ty = inferred_return(p, id, Returns::Block(body));
                        after_params(p, body.span.start, ty, &mut hint);
                    }
                }
                Node::Expr(x) => match &x.kind {
                    ExprKind::Call { callee, args }
                        if settings.parameter_names && written_callee(p, callee) =>
                    {
                        let names = callee_params(p, callee, args.len(), &|n| manifest_names(e, n));
                        for (arg, name) in args.iter().zip(names) {
                            if useful_name(&name)
                                && !(settings.suppress_matching && names_it(arg, &name))
                            {
                                hint(
                                    arg.span.start,
                                    format!("{name}:"),
                                    InlayHintKind::PARAMETER,
                                    (false, true),
                                );
                            }
                        }
                    }
                    ExprKind::Function(f) if settings.return_types && f.ret.is_none() => {
                        if let Some(id) = a.func_of(&**f) {
                            let ty = inferred_return(p, id, Returns::Block(&f.body));
                            after_params(p, f.body.span.start, ty, &mut hint);
                        }
                    }
                    ExprKind::Lambda(l) if settings.return_types && l.ret.is_none() => {
                        if let Some(id) = a.func_of(&**l) {
                            let body = match &l.body {
                                LambdaBody::Expr(b) => Returns::Expr(b),
                                LambdaBody::Block(b) => Returns::Block(b),
                            };
                            let ty = inferred_return(p, id, body);
                            let from = l.params.last().map_or(x.span.start, |q| q.name.span.end);
                            if let Some(at) = arrow_after(p, from)
                                && let Some(t) = ty
                            {
                                hint(at, format!("-> {t}"), InlayHintKind::TYPE, (true, true));
                            }
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
            true
        });
    }
    out.sort_by_key(|(at, _)| *at);
    out.into_iter().map(|(_, h)| h).collect()
}

/// Whether a name is written in the sources where it is located (lsx: not a name the passes
/// made).
fn written(p: &Analysed, name: &Ident) -> bool {
    !p.lsx || crate::program::source_name(&name.name, p.text_of(name.span))
}

/// lsx: whether a call's function is named in the sources (not a call the passes made).
fn written_callee(p: &Analysed, callee: &Expr) -> bool {
    match &callee.kind {
        ExprKind::Ident(n) => !p.lsx || crate::program::source_name(n, p.text_of(callee.span)),
        // (a property's accessor: `o.p = v` is no call in the sources)
        ExprKind::Member { name, .. } => {
            written(p, name)
                && !(p.lsx
                    && (name.name.starts_with("get_") || name.name.starts_with("set_"))
                    && p.text_of(name.span) != name.name)
        }
        _ => true,
    }
}

/// A type worth showing, as text.
fn shown(a: &Analysis, t: &Type) -> Option<String> {
    if matches!(
        t,
        Type::Any | Type::Error | Type::Warning | Type::Empty | Type::Null | Type::Void
    ) {
        return None;
    }
    let s = t.display(a);
    Some(if s.chars().count() > MAX_TYPE {
        let cut: String = s.chars().take(MAX_TYPE - 1).collect();
        format!("{cut}…")
    } else {
        s
    })
}

/// `: T` after the names of `var` declarations (locals and globals) and `var` loop variables.
/// Adds a hint: position (combined offset), label, kind, padding (left, right).
type Hint<'h> = dyn FnMut(u32, String, InlayHintKind, (bool, bool)) + 'h;

fn variable_types(p: &Analysed, s: &Stmt, hint: &mut Hint<'_>) {
    let a = &p.analysis;
    let ix = &p.index;
    let var_hint = |name: &Ident, ty: Option<Type>, hint: &mut Hint<'_>| {
        if !written(p, name) {
            return;
        }
        if let Some(t) = ty.as_ref().and_then(|t| shown(a, t)) {
            hint(
                name.span.end,
                format!(": {t}"),
                InlayHintKind::TYPE,
                (false, false),
            );
        }
    };
    let item_type = |item: &VarItem| -> Option<Type> {
        if let Some(v) = a.decl(item) {
            return ix.var_types.get(&v).cloned();
        }
        let g = a.global_decls.get(&leekscript_analysis::NodeId::of(item))?;
        ix.global_types.get(g).cloned()
    };
    match &s.kind {
        StmtKind::Var(v) if matches!(v.kind, DeclKind::Var(_)) => {
            for item in v.items.iter().filter(|i| i.init.is_some()) {
                var_hint(&item.name, item_type(item), hint);
            }
        }
        StmtKind::Global(g) if g.ty.is_none() => {
            for item in g.items.iter().filter(|i| i.init.is_some()) {
                var_hint(&item.name, item_type(item), hint);
            }
        }
        StmtKind::For(f) if matches!(f.binding.decl, ForDecl::Var(_)) => {
            let t = a
                .decl(&f.binding)
                .and_then(|v| ix.var_types.get(&v).cloned());
            var_hint(&f.binding.name, t, hint);
        }
        StmtKind::ForIn(f) => {
            // Untyped loop variables: the key / element type of the iterable.
            let (key, value) = match expr_type(p, &f.iterable).without_null() {
                Type::Array(e) => (Some(Type::Int), Some(*e)),
                Type::Map(k, v) => (Some(*k), Some(*v)),
                Type::Set(e) => (None, Some(*e)),
                Type::Interval(e) => (None, Some(*e)),
                Type::Str => (Some(Type::Int), Some(Type::Str)),
                _ => (None, None),
            };
            let pairs = [(f.key.as_ref(), key), (Some(&f.value), value)];
            for (b, elem) in pairs {
                let Some(b) = b else { continue };
                if matches!(b.decl, ForDecl::Var(_)) {
                    let t = a
                        .decl(b)
                        .and_then(|v| ix.var_types.get(&v).cloned())
                        .filter(|t| !t.is_any())
                        .or(elem);
                    var_hint(&b.name, t, hint);
                }
            }
        }
        _ => {}
    }
}

/// The static type of an expression; for a variable of type `any`, its best known type
/// (declared, else that of its initialiser).
pub fn expr_type(p: &Analysed, e: &Expr) -> Type {
    let t = p.analysis.type_of(e);
    if !t.is_any() {
        return t;
    }
    match (&e.kind, p.analysis.binding(e)) {
        (ExprKind::Ident(_), Some(leekscript_analysis::Binding::Local(v))) => {
            p.index.var_types.get(v).cloned().unwrap_or(t)
        }
        (ExprKind::Ident(_), Some(leekscript_analysis::Binding::Global(g))) => {
            p.index.global_types.get(g).cloned().unwrap_or(t)
        }
        _ => t,
    }
}

/// What a function returns from.
enum Returns<'a> {
    Block(&'a Block),
    Expr(&'a Expr),
}

/// The inferred return type of a function with a block body, without a declared one.
pub fn return_type(p: &Analysed, id: FuncId, body: &Block) -> Option<Type> {
    inferred(p, id, Returns::Block(body))
}

/// [`inferred`] as shown.
fn inferred_return(p: &Analysed, id: FuncId, body: Returns<'_>) -> Option<String> {
    shown(&p.analysis, &inferred(p, id, body)?)
}

/// The type a function without a declared return type returns: the union of its `return`s
/// (v5's own inference when it made one). `None` when it returns nothing or `any`.
fn inferred(p: &Analysed, id: FuncId, body: Returns<'_>) -> Option<Type> {
    let a = &p.analysis;
    let f = &a.funcs[id];
    if f.ret_declared {
        return None;
    }
    if p.version.number() >= 5 && f.kind == FuncKind::Named && !f.ret.is_any() {
        return Some(f.ret.clone());
    }
    let ty = match body {
        Returns::Expr(e) => expr_type(p, e),
        Returns::Block(b) => {
            let mut types = Vec::new();
            let mut valued = false;
            walk(&b.statements, &mut |n, enter| {
                if !enter {
                    return true;
                }
                match n {
                    // Nested functions return for themselves.
                    Node::Expr(x)
                        if matches!(x.kind, ExprKind::Function(_) | ExprKind::Lambda(_)) =>
                    {
                        false
                    }
                    Node::Stmt(s) => {
                        match &s.kind {
                            StmtKind::Function(_) | StmtKind::Class(_) => return false,
                            StmtKind::Return(r) => match &r.value {
                                Some(v) => {
                                    valued = true;
                                    types.push(expr_type(p, v));
                                }
                                None => types.push(Type::Null),
                            },
                            _ => {}
                        }
                        true
                    }
                    _ => true,
                }
            });
            if !valued {
                return None;
            }
            if !ends_with_return(b) {
                types.push(Type::Null);
            }
            Type::union(types)
        }
    };
    if ty.is_any() || ty.members().iter().any(Type::is_any) {
        return None;
    }
    Some(ty)
}

fn ends_with_return(b: &Block) -> bool {
    matches!(
        b.statements.last().map(|s| &s.kind),
        Some(StmtKind::Return(r)) if !r.optional
    )
}

/// A `-> T` hint after the `)` that closes the parameters before a body starting at `body`.
fn after_params(p: &Analysed, body: u32, ty: Option<String>, hint: &mut Hint<'_>) {
    let Some(ty) = ty else { return };
    let (fi, off) = p.locate(body as usize);
    let text = &p.files[fi].text[..off];
    if let Some(close) = text.rfind(')')
        && text[close + 1..].trim().is_empty()
    {
        let at = p.files[fi].start + close + 1;
        hint(
            at as u32,
            format!("-> {ty}"),
            InlayHintKind::TYPE,
            (true, false),
        );
    }
}

/// The start of the `=>` / `->` arrow of a lambda after its parameters.
fn arrow_after(p: &Analysed, from: u32) -> Option<u32> {
    let (fi, off) = p.locate(from as usize);
    let text = &p.files[fi].text;
    let rest = text.get(off..)?;
    let i = rest.find("=>").into_iter().chain(rest.find("->")).min()?;
    // Only a `)` and blanks may separate the parameters from the arrow.
    rest[..i]
        .chars()
        .all(|c| c == ')' || c.is_whitespace())
        .then(|| (p.files[fi].start + off + i) as u32)
}

/// The parameter names of what a call calls (the overload matching the argument count).
fn callee_params(
    p: &Analysed,
    callee: &Expr,
    n_args: usize,
    host: &dyn Fn(&str) -> Option<Vec<String>>,
) -> Vec<String> {
    let a = &p.analysis;
    let name_span = match &callee.kind {
        ExprKind::Ident(_) => callee.span,
        ExprKind::Member { name, .. } => name.span,
        _ => return Vec::new(),
    };
    let Some(o) = p
        .index
        .occ_at(name_span.start as usize)
        .filter(|o| o.span == name_span)
    else {
        return Vec::new();
    };
    let funcs: Vec<FuncId> = match &o.sym {
        Sym::Function(name) => a
            .funcs
            .iter()
            .enumerate()
            .filter(|(_, f)| f.kind == FuncKind::Named && &f.name == name)
            .map(|(i, _)| i)
            .collect(),
        Sym::Member(c, name) => {
            let k = &a.classes[*c];
            k.methods
                .iter()
                .chain(&k.static_methods)
                .filter(|m| &m.name == name)
                .map(|m| m.func)
                .collect()
        }
        Sym::Class(c) => a.classes[*c].constructors.iter().map(|m| m.func).collect(),
        Sym::System(name) => return host(name).unwrap_or_default(),
        _ => return Vec::new(),
    };
    let best = funcs
        .iter()
        .copied()
        .find(|&f| a.funcs[f].min_args <= n_args && n_args <= a.funcs[f].params.len())
        .or_else(|| funcs.first().copied());
    best.map(|f| {
        a.funcs[f]
            .params
            .iter()
            .map(|&v| a.vars[v].name.clone())
            .collect()
    })
    .unwrap_or_default()
}

/// Whether a parameter name says something (not `arg0`, `_`).
fn useful_name(name: &str) -> bool {
    let generic = name
        .strip_prefix("arg")
        .is_some_and(|d| d.chars().all(|c| c.is_ascii_digit()));
    !generic && name.chars().any(|c| c.is_alphanumeric()) && name != "_"
}

/// Whether an argument already names the parameter: a name (variable, field) equal to it, or
/// starting or ending with it (`cells` for `cell`, `fromCell` for `cell`), case aside.
pub fn names_it(arg: &Expr, param: &str) -> bool {
    let word = match &arg.kind {
        ExprKind::Ident(n) => n.as_str(),
        ExprKind::Member { name, .. } => name.name.as_str(),
        ExprKind::Call { callee, .. } => match &callee.kind {
            ExprKind::Ident(n) => n.as_str(),
            ExprKind::Member { name, .. } => name.name.as_str(),
            _ => return false,
        },
        _ => return false,
    };
    let (w, p) = (word.to_lowercase(), param.to_lowercase());
    !p.is_empty() && (w == p || w.ends_with(&p) || w.starts_with(&p))
}
