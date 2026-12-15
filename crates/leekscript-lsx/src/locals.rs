//! Local variables: declarations moved to their first assignment, single-use values forwarded.
//!
//! ```text
//! var g_0 = 0, g_1 = 0             var g_0 = a | b        (sunk: the 0s were never read)
//! g_0 = a | b                →     var g_1 = c
//! g_1 = c
//!
//! var u = 12 * l                   if (near(12 * l, 2 * p)) …   (forwarded)
//! var v = 2 * p              →
//! if (near(u, v)) …
//! ```
//!
//! In function and method bodies without lambdas, per statement list:
//! - **Sinking.** An item `x = literal` of a declaration whose first mention after it in the
//!   list is a statement `x = e` (`e` not reading `x`): the item goes and that statement
//!   declares `x = e` (same declaration kind). Saves the literal's assignment.
//! - **Forwarding.** An item `x = e` of an untyped `var` declaration, `x` mentioned once after
//!   it in the list, as a read outside any loop or lambda of the statement holding it: `e`
//!   replaces the read and the item goes. `e` only reads (no call, assignment or `new`);
//!   nothing up to the use writes a name `e` reads; when `e` reads more than locals (globals,
//!   elements, fields), nothing up to the use calls or writes an element or field. Saves the
//!   assignment; `e` is evaluated once, later, to the same value.
//!
//! A local `x` stays when the program names `u_x`: v2–4 compile `x` to the Java variable `u_x`,
//! which masks a field or global of that name in the declaration's scope.

use std::collections::HashSet;

use leekscript_syntax::ast::*;

use crate::tidy::Names;
use crate::visit::*;

/// Applies both rewrites to `program`; how many items moved or forwarded.
pub fn run(program: &mut Program) -> usize {
    let masking = masking(program);
    let mut l = Locals {
        count: 0,
        masking: &masking,
    };
    walk_program(&mut l, program);
    l.count
}

/// v2–4 compile a local `x` to a Java variable `u_x`, which masks a field or global of that
/// name where the local is declared: the names `x` for which the program names `u_x` (their
/// declarations are not to be moved).
pub(crate) fn masking(program: &mut Program) -> HashSet<String> {
    let mut names = Names::default();
    walk_program(&mut names, program);
    let mut members = Members(HashSet::new());
    walk_program(&mut members, program);
    names
        .0
        .into_keys()
        .chain(members.0)
        .filter_map(|n| n.strip_prefix("u_").map(str::to_string))
        .collect()
}

/// Member names (fields, methods, accessed members).
struct Members(HashSet<String>);

impl VisitMut for Members {
    fn visit_member(&mut self, m: &mut ClassMember) {
        if let MemberKind::Field { name, .. } | MemberKind::Method { name, .. } = &m.kind {
            self.0.insert(name.name.clone());
        }
        walk_member(self, m);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Member { name, .. } = &e.kind {
            self.0.insert(name.name.clone());
        }
        walk_expr(self, e);
    }
}

struct Locals<'m> {
    count: usize,
    /// Names whose Java variable masks something (`x` when `u_x` exists).
    masking: &'m HashSet<String>,
}

impl VisitMut for Locals<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Function(f) = &mut s.kind {
            self.function(&f.params, &mut f.body);
            return;
        }
        walk_stmt(self, s);
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        match &mut m.kind {
            MemberKind::Method { params, body, .. } | MemberKind::Constructor { params, body } => {
                self.function(params, body);
            }
            _ => walk_member(self, m),
        }
    }
}

impl Locals<'_> {
    fn function(&mut self, params: &[Param], body: &mut Block) {
        let mut scan = Scan::default();
        walk_block(&mut scan, body);
        if scan.lambda {
            return;
        }
        let mut locals = scan.declared;
        locals.extend(params.iter().map(|p| p.name.name.clone()));
        let mut f = Function {
            locals: &locals,
            masking: self.masking,
            count: 0,
        };
        f.list(&mut body.statements);
        self.count += f.count;
    }
}

/// Declared names of a body, and whether it holds a lambda or a function.
#[derive(Default)]
struct Scan {
    declared: HashSet<String>,
    lambda: bool,
}

impl VisitMut for Scan {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &s.kind {
            StmtKind::Var(d) => self
                .declared
                .extend(d.items.iter().map(|i| i.name.name.clone())),
            StmtKind::For(f) => {
                self.declared.insert(f.binding.name.name.clone());
            }
            StmtKind::ForIn(f) => {
                self.declared.insert(f.value.name.name.clone());
                if let Some(k) = &f.key {
                    self.declared.insert(k.name.name.clone());
                }
            }
            StmtKind::Function(_) | StmtKind::Class(_) => self.lambda = true,
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if matches!(e.kind, ExprKind::Lambda(_) | ExprKind::Function(_)) {
            self.lambda = true;
        }
        walk_expr(self, e);
    }
}

/// What statements may change: names assigned, whether they call, whether they write an
/// element or a field.
#[derive(Default)]
struct Effects {
    written: HashSet<String>,
    calls: bool,
    places: bool,
}

/// The variable at the root of an assignment target (`a` of `a`, `a[i]`, `a.f`), and whether
/// the target is the variable itself.
fn root(e: &Expr) -> Option<(&str, bool)> {
    match &e.kind {
        ExprKind::Ident(n) => Some((n, true)),
        ExprKind::Paren(x) => root(x),
        ExprKind::Index { target, .. } => root(target).map(|(n, _)| (n, false)),
        ExprKind::Member { object, .. } => root(object).map(|(n, _)| (n, false)),
        _ => None,
    }
}

impl Effects {
    fn target(&mut self, t: &Expr) {
        match root(t) {
            Some((n, whole)) => {
                self.written.insert(n.to_string());
                self.places |= !whole;
            }
            None => self.places = true,
        }
    }
}

impl VisitMut for Effects {
    fn visit_expr(&mut self, e: &mut Expr) {
        match &e.kind {
            ExprKind::Call { .. }
            | ExprKind::Unary {
                op: UnaryOp::New, ..
            } => self.calls = true,
            ExprKind::Binary { op, left, .. } if op.is_assignment() => self.target(&left.clone()),
            ExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec,
                operand,
                ..
            }
            | ExprKind::Postfix {
                op: PostfixOp::Inc | PostfixOp::Dec,
                operand,
                ..
            } => self.target(&operand.clone()),
            _ => {}
        }
        walk_expr(self, e);
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &s.kind {
            StmtKind::Var(d) => self
                .written
                .extend(d.items.iter().map(|i| i.name.name.clone())),
            StmtKind::For(f) => {
                self.written.insert(f.binding.name.name.clone());
            }
            StmtKind::ForIn(f) => {
                self.written.insert(f.value.name.name.clone());
                if let Some(k) = &f.key {
                    self.written.insert(k.name.name.clone());
                }
            }
            _ => {}
        }
        walk_stmt(self, s);
    }
}

/// A value that only reads: no call, assignment, `new`, lambda.
fn reads_only(e: &Expr) -> bool {
    struct R(bool);
    impl VisitMut for R {
        fn visit_expr(&mut self, e: &mut Expr) {
            match &e.kind {
                ExprKind::Call { .. }
                | ExprKind::Lambda(_)
                | ExprKind::Function(_)
                | ExprKind::Postfix { .. }
                | ExprKind::Unary {
                    op: UnaryOp::New | UnaryOp::PreInc | UnaryOp::PreDec,
                    ..
                } => self.0 = false,
                ExprKind::Binary { op, .. } if op.is_assignment() => self.0 = false,
                // Literals that make a new value each time.
                ExprKind::Array(_)
                | ExprKind::Map(_)
                | ExprKind::Set(_)
                | ExprKind::Object(_)
                | ExprKind::Interval(_) => self.0 = false,
                _ => {}
            }
            walk_expr(self, e);
        }
    }
    let mut r = R(true);
    r.visit_expr(&mut e.clone());
    r.0
}

/// Whether `e` reads anything but local variables and literals (globals, elements, fields).
fn shared(e: &Expr, locals: &HashSet<String>) -> bool {
    struct S<'a>(bool, &'a HashSet<String>);
    impl VisitMut for S<'_> {
        fn visit_expr(&mut self, e: &mut Expr) {
            match &e.kind {
                ExprKind::Ident(n) if !self.1.contains(n) => self.0 = true,
                ExprKind::Index { .. } | ExprKind::Member { .. } | ExprKind::This => self.0 = true,
                _ => {}
            }
            walk_expr(self, e);
        }
    }
    let mut s = S(false, locals);
    s.visit_expr(&mut e.clone());
    s.0
}

fn literal(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Number(_) | ExprKind::Bool(_) | ExprKind::Null | ExprKind::String(_) => true,
        ExprKind::Paren(x) => literal(x),
        _ => false,
    }
}

fn names_of(s: &mut Stmt) -> Names {
    let mut n = Names::default();
    n.visit_stmt(s);
    n
}

/// `x = e` as a statement: `e`.
fn plain_assign<'a>(s: &'a Stmt, x: &str) -> Option<&'a Expr> {
    match &s.kind {
        StmtKind::Expr(Expr {
            kind:
                ExprKind::Binary {
                    op: BinaryOp::Assign,
                    left,
                    right,
                    ..
                },
            ..
        }) if matches!(&left.kind, ExprKind::Ident(n) if n == x) => Some(right),
        _ => None,
    }
}

struct Function<'a> {
    locals: &'a HashSet<String>,
    masking: &'a HashSet<String>,
    count: usize,
}

impl Function<'_> {
    fn list(&mut self, list: &mut Vec<Stmt>) {
        for s in list.iter_mut() {
            Nested(self).visit_stmt(s);
        }
        while self.sink(list) || self.forward(list) {}
    }

    /// One sinking; whether it happened.
    fn sink(&mut self, list: &mut Vec<Stmt>) -> bool {
        for k in 0..list.len() {
            let StmtKind::Var(d) = &list[k].kind else {
                continue;
            };
            let d = d.clone();
            if !d.annotations.is_empty() {
                continue;
            }
            for (n, item) in d.items.iter().enumerate() {
                if !item.init.as_ref().is_some_and(literal) {
                    continue;
                }
                let x = item.name.name.clone();
                if self.masking.contains(&x) {
                    continue;
                }
                let Some(j) =
                    (k + 1..list.len()).find(|&j| names_of(&mut list[j]).0.contains_key(&x))
                else {
                    continue;
                };
                let Some(e) = plain_assign(&list[j], &x) else {
                    continue;
                };
                if names_of(&mut Stmt {
                    kind: StmtKind::Expr(e.clone()),
                    span: e.span,
                })
                .0
                .contains_key(&x)
                {
                    continue;
                }
                let e = e.clone();
                let span = list[j].span;
                let StmtKind::Var(dk) = &mut list[k].kind else {
                    unreachable!()
                };
                let mut moved = dk.items.remove(n);
                moved.init = Some(e);
                let decl = VarDecl {
                    annotations: Vec::new(),
                    kind: dk.kind.clone(),
                    items: vec![moved],
                };
                let empty = dk.items.is_empty();
                list[j] = Stmt {
                    kind: StmtKind::Var(decl),
                    span,
                };
                if empty {
                    list.remove(k);
                }
                self.count += 1;
                return true;
            }
        }
        false
    }

    /// One forwarding; whether it happened.
    fn forward(&mut self, list: &mut Vec<Stmt>) -> bool {
        for k in 0..list.len() {
            let StmtKind::Var(d) = &list[k].kind else {
                continue;
            };
            let d = d.clone();
            if !d.annotations.is_empty() || !matches!(d.kind, DeclKind::Var(_)) {
                continue;
            }
            for (n, item) in d.items.iter().enumerate() {
                let Some(e) = &item.init else { continue };
                if !reads_only(e) {
                    continue;
                }
                let x = item.name.name.clone();
                if self.masking.contains(&x) {
                    continue;
                }
                // Mentioned nowhere else in the declaration.
                let mut others = d.clone();
                others.items.remove(n);
                if names_of(&mut Stmt {
                    kind: StmtKind::Var(others),
                    span: list[k].span,
                })
                .0
                .contains_key(&x)
                {
                    continue;
                }
                // Exactly one mention after it.
                let mut j = None;
                let mut total = 0;
                for (i, s) in list.iter_mut().enumerate().skip(k + 1) {
                    let c = names_of(s).0.get(&x).copied().unwrap_or(0);
                    if c > 0 && j.is_none() {
                        j = Some(i);
                    }
                    total += c;
                }
                let (Some(j), 1) = (j, total) else { continue };
                // Nothing up to the use changes what `e` reads.
                let mut fx = Effects::default();
                for s in &mut list[k + 1..=j] {
                    fx.visit_stmt(s);
                }
                let reads = names_of(&mut Stmt {
                    kind: StmtKind::Expr(e.clone()),
                    span: e.span,
                });
                if reads.0.keys().any(|r| fx.written.contains(r)) {
                    continue;
                }
                if shared(e, self.locals) && (fx.calls || fx.places) {
                    continue;
                }
                let e = e.clone();
                let mut put = Put {
                    name: &x,
                    value: &e,
                    loops: 0,
                    done: false,
                    refused: false,
                };
                let mut probe = list[j].clone();
                put.visit_stmt(&mut probe);
                if !put.done || put.refused {
                    continue;
                }
                list[j] = probe;
                let StmtKind::Var(dk) = &mut list[k].kind else {
                    unreachable!()
                };
                dk.items.remove(n);
                if dk.items.is_empty() {
                    list.remove(k);
                }
                self.count += 1;
                return true;
            }
        }
        false
    }
}

/// Visits the statement lists below a statement.
struct Nested<'a, 'b>(&'a mut Function<'b>);

impl VisitMut for Nested<'_, '_> {
    fn visit_block(&mut self, b: &mut Block) {
        self.0.list(&mut b.statements);
    }

    fn visit_body(&mut self, b: &mut Body) {
        match b {
            Body::Block(block) => self.0.list(&mut block.statements),
            Body::Single(s) => self.visit_stmt(s),
            Body::Empty(_) => {}
        }
    }
}

/// Replaces the read of `name` by `value`; refuses inside loops, as a target, or as an
/// operand of `++`/`--`.
struct Put<'a> {
    name: &'a str,
    value: &'a Expr,
    loops: usize,
    done: bool,
    refused: bool,
}

impl VisitMut for Put<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        let lp = matches!(
            s.kind,
            StmtKind::For(_)
                | StmtKind::ForIn(_)
                | StmtKind::ForIt(_)
                | StmtKind::While(_)
                | StmtKind::DoWhile(_)
        );
        self.loops += usize::from(lp);
        walk_stmt(self, s);
        self.loops -= usize::from(lp);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        match &mut e.kind {
            ExprKind::Ident(n) if n == self.name => {
                if self.loops > 0 {
                    self.refused = true;
                } else {
                    *e = self.value.clone();
                    self.done = true;
                }
                return;
            }
            ExprKind::Binary { op, left, .. } if op.is_assignment() => {
                if matches!(root(left), Some((n, _)) if n == self.name) {
                    self.refused = true;
                }
            }
            ExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec,
                operand,
                ..
            }
            | ExprKind::Postfix {
                op: PostfixOp::Inc | PostfixOp::Dec,
                operand,
                ..
            } => {
                if matches!(root(operand), Some((n, _)) if n == self.name) {
                    self.refused = true;
                }
            }
            _ => {}
        }
        walk_expr(self, e);
    }
}
