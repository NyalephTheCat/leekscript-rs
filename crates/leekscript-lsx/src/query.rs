//! Small questions about the tree that several passes ask: the names a statement declares, the
//! place an expression writes, whether an expression only reads, which names occur.

use std::collections::HashMap;

use leekscript_syntax::ast::*;

use crate::visit::{VisitMut, walk_expr, walk_param, walk_stmt};

/// Occurrences of every name: variables read or declared, parameters, functions, classes,
/// type names.
#[derive(Default)]
pub(crate) struct Names(pub(crate) HashMap<String, usize>);

impl Names {
    pub(crate) fn add(&mut self, n: &str) {
        *self.0.entry(n.to_string()).or_default() += 1;
    }

    /// How many times `n` occurs.
    pub(crate) fn count(&self, n: &str) -> usize {
        self.0.get(n).copied().unwrap_or(0)
    }

    /// The names of an expression.
    pub(crate) fn of_expr(e: &Expr) -> Self {
        let mut n = Self::default();
        n.visit_expr(&mut e.clone());
        n
    }

    /// The names of a class member.
    pub(crate) fn of_member(m: &ClassMember) -> Self {
        let mut n = Self::default();
        n.visit_member(&mut m.clone());
        n
    }

    /// The names of a statement.
    pub(crate) fn of_stmt(s: &Stmt) -> Self {
        let mut n = Self::default();
        n.visit_stmt(&mut s.clone());
        n
    }
}

impl VisitMut for Names {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &s.kind {
            StmtKind::Global(g) => g.items.iter().for_each(|i| self.add(&i.name.name)),
            StmtKind::Function(f) => self.add(&f.name.name),
            StmtKind::Class(c) => self.add(&c.name.name),
            _ => declared(s).into_iter().for_each(|n| self.add(n)),
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &e.kind {
            self.add(n);
        }
        walk_expr(self, e);
    }

    fn visit_param(&mut self, p: &mut Param) {
        self.add(&p.name.name);
        walk_param(self, p);
    }

    fn visit_type(&mut self, t: &mut TypeExpr) {
        if let TypeKind::Named(n) = &t.kind {
            self.add(n);
        }
    }
}

/// The local variables a statement itself declares: a `var` declaration's items, a `for`
/// loop's variable, a `for … in` loop's value and key.
pub(crate) fn declared(s: &Stmt) -> Vec<&str> {
    match &s.kind {
        StmtKind::Var(d) => d.items.iter().map(|i| i.name.name.as_str()).collect(),
        StmtKind::For(f) => vec![&f.binding.name.name],
        StmtKind::ForIn(f) => std::iter::once(&f.value)
            .chain(&f.key)
            .map(|b| b.name.name.as_str())
            .collect(),
        _ => Vec::new(),
    }
}

/// Whether a statement is a loop.
pub(crate) fn is_loop(s: &Stmt) -> bool {
    matches!(
        s.kind,
        StmtKind::For(_)
            | StmtKind::ForIn(_)
            | StmtKind::ForIt(_)
            | StmtKind::While(_)
            | StmtKind::DoWhile(_)
    )
}

/// The place `e` writes: the target of an assignment (compound ones included) or the operand
/// of `++` / `--`.
pub(crate) fn written(e: &Expr) -> Option<&Expr> {
    match &e.kind {
        ExprKind::Binary { op, left, .. } if op.is_assignment() => Some(left),
        ExprKind::Unary {
            op: UnaryOp::PreInc | UnaryOp::PreDec,
            operand,
            ..
        }
        | ExprKind::Postfix {
            op: PostfixOp::Inc | PostfixOp::Dec,
            operand,
            ..
        } => Some(operand),
        _ => None,
    }
}

/// The variable a place is rooted at (`a` of `a`, `a[i]`, `a.f`), and whether the place is
/// that variable itself.
pub(crate) fn root(e: &Expr) -> Option<(&str, bool)> {
    match &e.kind {
        ExprKind::Ident(n) => Some((n, true)),
        ExprKind::Paren(x) => root(x),
        ExprKind::Index { target, .. } => root(target).map(|(n, _)| (n, false)),
        ExprKind::Member { object, .. } => root(object).map(|(n, _)| (n, false)),
        _ => None,
    }
}

/// Whether evaluating `e` may have effects: a call, `new`, an assignment, `++` / `--`, a
/// non-null assertion `x!` (it may fail).
pub(crate) fn has_effects(e: &Expr) -> bool {
    any_expr(e, |x| {
        written(x).is_some()
            || matches!(
                x.kind,
                ExprKind::Call { .. }
                    | ExprKind::Postfix { .. }
                    | ExprKind::Unary {
                        op: UnaryOp::New,
                        ..
                    }
            )
    })
}

/// Whether `e` only reads: no effects, no function made, no literal making a new container
/// (each evaluation would make another).
pub(crate) fn reads_only(e: &Expr) -> bool {
    !has_effects(e)
        && !any_expr(e, |x| {
            matches!(
                x.kind,
                ExprKind::Lambda(_)
                    | ExprKind::Function(_)
                    | ExprKind::Array(_)
                    | ExprKind::Map(_)
                    | ExprKind::Set(_)
                    | ExprKind::Object(_)
                    | ExprKind::Interval(_)
            )
        })
}

/// Whether `e` or an expression inside it satisfies `test`.
pub(crate) fn any_expr(e: &Expr, test: impl Fn(&Expr) -> bool) -> bool {
    struct Any<F>(F, bool);
    impl<F: Fn(&Expr) -> bool> VisitMut for Any<F> {
        fn visit_expr(&mut self, e: &mut Expr) {
            if self.1 || (self.0)(e) {
                self.1 = true;
                return;
            }
            walk_expr(self, e);
        }
    }
    let mut a = Any(test, false);
    a.visit_expr(&mut e.clone());
    a.1
}

/// Whether `e` is a literal number, boolean, string or `null`.
pub(crate) fn literal(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Number(_) | ExprKind::Bool(_) | ExprKind::Null | ExprKind::String(_) => true,
        ExprKind::Paren(x) => literal(x),
        _ => false,
    }
}
