//! `@inline` functions: calls replaced by the function's expression.
//!
//! A call costs one operation (operations spec §2.4, measured in leekwars-bloom
//! `docs/bench.md` Q3); inlining saves it, and exposes constant arguments to folding.
//!
//! An inline function is `@inline function f(a, b) { return expr }`: one `return` of an
//! expression, untyped parameters and no return type (typed ones convert values, which the
//! inlined expression would not; `@inline("value")`, given to the methods of value classes,
//! keeps them: there the arguments already have those types). At each call `f(x, y)`, the parameters are replaced by the
//! arguments when that keeps the meaning:
//! - an argument that is a variable, a literal or `this` may be used any number of times;
//! - any other argument only when its parameter is used exactly once, and such arguments are
//!   used in the order they are passed (evaluation order is kept).
//!
//! Other calls stay calls. Inline functions may call each other (expanded up to
//! [`MAX_DEPTH`] levels); the declaration is removed once nothing refers to it.
//!
//! The expression's names are resolved where it is inlined: a local variable of the caller
//! named like a global the function reads would capture it. Inline functions are meant to be
//! small accessors over parameters and constants.

use std::collections::HashMap;

use leekscript_syntax::ast::*;
use leekscript_syntax::{Program, Span};

use crate::compile::Error;
use crate::visit::{VisitMut, walk_expr, walk_program};

/// Nesting limit of inline expansions (recursion guard).
pub const MAX_DEPTH: usize = 8;

struct InlineFn {
    /// The declaration's name.
    name: Span,
    params: Vec<String>,
    body: Expr,
}

/// Runs the pass on `program`.
/// `links` gets each expanded call's name → the function's name.
pub fn run(program: &mut Program, links: &mut Vec<(Span, Span)>) -> Vec<Error> {
    let mut errors = Vec::new();
    let mut fns: HashMap<String, InlineFn> = HashMap::new();
    for s in &program.statements {
        let StmtKind::Function(f) = &s.kind else {
            continue;
        };
        if !f.annotations.iter().any(|a| a.name.name == "inline") {
            continue;
        }
        let name = &f.name.name;
        // `@inline("value")` (value-class methods): the arguments already have the
        // parameters' types, so the types may stay (on the calls left).
        let typed = f.annotations.iter().any(|a| {
            a.name.name == "inline"
                && a.args
                    .iter()
                    .any(|x| matches!(&x.value.kind, ExprKind::String(s) if s.value == "value"))
        });
        if (!typed && f.ret.is_some())
            || f.params
                .iter()
                .any(|p| (!typed && p.ty.is_some()) || p.default.is_some())
        {
            errors.push(Error::new(
                format!("@inline {name}: parameters and result must be untyped, without defaults"),
                f.name.span,
            ));
            continue;
        }
        match f.body.statements.as_slice() {
            [
                Stmt {
                    kind:
                        StmtKind::Return(ReturnStmt {
                            optional: false,
                            value: Some(e),
                        }),
                    ..
                },
            ] => {
                fns.insert(
                    name.clone(),
                    InlineFn {
                        name: f.name.span,
                        params: f.params.iter().map(|p| p.name.name.clone()).collect(),
                        body: e.clone(),
                    },
                );
            }
            _ => errors.push(Error::new(
                format!("@inline {name}: the body must be a single `return expression`"),
                f.name.span,
            )),
        }
    }
    if fns.is_empty() || !errors.is_empty() {
        return errors;
    }
    let mut pass = Inline {
        fns: &fns,
        depth: 0,
        links,
    };
    walk_program(&mut pass, program);
    // Remove the declarations nothing refers to any more.
    let mut refs = References::default();
    walk_program(&mut refs, program);
    program.statements.retain(|s| match &s.kind {
        StmtKind::Function(f) if fns.contains_key(&f.name.name) => {
            refs.names.contains_key(&f.name.name)
        }
        _ => true,
    });
    errors
}

struct Inline<'a> {
    fns: &'a HashMap<String, InlineFn>,
    depth: usize,
    links: &'a mut Vec<(Span, Span)>,
}

impl VisitMut for Inline<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        if self.depth >= MAX_DEPTH {
            return;
        }
        let ExprKind::Call { callee, args } = &e.kind else {
            return;
        };
        let ExprKind::Ident(name) = &callee.kind else {
            return;
        };
        let Some(f) = self.fns.get(name) else {
            return;
        };
        if args.len() != f.params.len() {
            return;
        }
        let Some(mut body) = substitute(f, args, self.fns) else {
            return;
        };
        if self.depth == 0 && callee.span.start < callee.span.end {
            self.links.push((callee.span, f.name));
        }
        // Expand inline calls inside the substituted body.
        self.depth += 1;
        self.visit_expr(&mut body);
        self.depth -= 1;
        // The tree keeps the grouping; the printer adds the parentheses it needs.
        *e = body;
    }
}

fn simple(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Ident(_)
        | ExprKind::This
        | ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::Null => true,
        ExprKind::Paren(x) => simple(x),
        _ => false,
    }
}

/// `a[k]`: a plain variable at an integer literal.
fn literal_element(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Index {
            target,
            index,
            optional: false,
        } => {
            matches!(target.kind, ExprKind::Ident(_))
                && matches!(
                    index.kind,
                    ExprKind::Number(NumberLit {
                        value: NumberValue::Integer(_),
                        ..
                    })
                )
        }
        ExprKind::Paren(x) => literal_element(x),
        _ => false,
    }
}

/// Whether `e` assigns nothing and calls nothing but calm `@inline` functions.
fn calm(e: &Expr, fns: &HashMap<String, InlineFn>, depth: usize) -> bool {
    struct Calm<'a> {
        ok: bool,
        fns: &'a HashMap<String, InlineFn>,
        depth: usize,
    }
    impl VisitMut for Calm<'_> {
        fn visit_expr(&mut self, e: &mut Expr) {
            match &e.kind {
                ExprKind::Call { callee, .. }
                    if self.depth < 8
                        && matches!(&callee.kind, ExprKind::Ident(n)
                            if self.fns.get(n).is_some_and(|f| calm(&f.body, self.fns, self.depth + 1))) =>
                    {}
                ExprKind::Call { .. }
                | ExprKind::Lambda(_)
                | ExprKind::Function(_)
                | ExprKind::Postfix { .. }
                | ExprKind::Unary {
                    op: UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::New,
                    ..
                } => self.ok = false,
                ExprKind::Binary { op, .. } if op.is_assignment() => self.ok = false,
                _ => {}
            }
            walk_expr(self, e);
        }
    }
    let mut c = Calm {
        ok: true,
        fns,
        depth,
    };
    c.visit_expr(&mut e.clone());
    c.ok
}

/// The function's expression with its parameters replaced by `args`, when that keeps the
/// call's meaning (module documentation).
fn substitute(f: &InlineFn, args: &[Expr], fns: &HashMap<String, InlineFn>) -> Option<Expr> {
    // Uses of each parameter, in evaluation (source) order.
    let mut order = Uses {
        params: &f.params,
        seen: Vec::new(),
        shadowed: false,
    };
    let mut probe = f.body.clone();
    order.visit_expr(&mut probe);
    if order.shadowed {
        return None;
    }
    let mut complex_order = Vec::new();
    // An element read at a literal index (a plain variable after `crate::scalars`) may be
    // repeated when nothing in the body can change the element between the reads.
    let still = calm(&f.body, fns, 0);
    for (i, a) in args.iter().enumerate() {
        let uses = order.seen.iter().filter(|&&p| p == i).count();
        if !simple(a) && !(still && literal_element(a)) {
            if uses != 1 {
                return None;
            }
            complex_order.push(order.seen.iter().position(|&p| p == i)?);
        }
    }
    if complex_order.windows(2).any(|w| w[0] > w[1]) {
        return None;
    }
    let mut body = f.body.clone();
    let mut sub = Subst {
        params: &f.params,
        args,
    };
    sub.visit_expr(&mut body);
    Some(body)
}

struct Uses<'a> {
    params: &'a [String],
    /// Parameter index of each use, in order.
    seen: Vec<usize>,
    /// A lambda or function inside redeclares names: not inlined.
    shadowed: bool,
}

impl VisitMut for Uses<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        match &e.kind {
            ExprKind::Ident(n) => {
                if let Some(i) = self.params.iter().position(|p| p == n) {
                    self.seen.push(i);
                }
            }
            ExprKind::Lambda(_) | ExprKind::Function(_) => self.shadowed = true,
            _ => walk_expr(self, e),
        }
    }
}

struct Subst<'a> {
    params: &'a [String],
    args: &'a [Expr],
}

impl VisitMut for Subst<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &e.kind {
            if let Some(i) = self.params.iter().position(|p| p == n) {
                *e = self.args[i].clone();
            }
            return;
        }
        walk_expr(self, e);
    }
}

/// Identifiers read anywhere (to find inline functions still referred to).
#[derive(Default)]
struct References {
    names: HashMap<String, usize>,
}

impl VisitMut for References {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &e.kind {
            *self.names.entry(n.clone()).or_default() += 1;
        }
        walk_expr(self, e);
    }
}
