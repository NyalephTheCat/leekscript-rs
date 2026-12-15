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

use crate::query::{Names, declared, is_loop, literal, reads_only, root, written};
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
        self.declared
            .extend(declared(s).into_iter().map(str::to_string));
        self.lambda |= matches!(s.kind, StmtKind::Function(_) | StmtKind::Class(_));
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        self.lambda |= matches!(e.kind, ExprKind::Lambda(_) | ExprKind::Function(_));
        walk_expr(self, e);
    }
}

/// What statements may change: the variables they assign or declare, whether they call (or
/// make an object), whether they write an element or a field.
#[derive(Default)]
struct Effects {
    written: HashSet<String>,
    calls: bool,
    places: bool,
}

impl VisitMut for Effects {
    fn visit_expr(&mut self, e: &mut Expr) {
        self.calls |= matches!(
            e.kind,
            ExprKind::Call { .. }
                | ExprKind::Unary {
                    op: UnaryOp::New,
                    ..
                }
        );
        if let Some(t) = written(e) {
            match root(t) {
                Some((n, whole)) => {
                    self.written.insert(n.to_string());
                    self.places |= !whole;
                }
                None => self.places = true,
            }
        }
        walk_expr(self, e);
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        self.written
            .extend(declared(s).into_iter().map(str::to_string));
        walk_stmt(self, s);
    }
}

/// Whether `e` reads anything but local variables and literals (globals, elements, fields).
fn shared(e: &Expr, locals: &HashSet<String>) -> bool {
    crate::query::any_expr(e, |x| match &x.kind {
        ExprKind::Ident(n) => !locals.contains(n),
        ExprKind::Index { .. } | ExprKind::Member { .. } | ExprKind::This => true,
        _ => false,
    })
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

/// The items of the `var` declarations of a list: (statement, item) positions.
fn items(list: &[Stmt]) -> Vec<(usize, usize)> {
    list.iter()
        .enumerate()
        .filter_map(|(k, s)| match &s.kind {
            StmtKind::Var(d) if d.annotations.is_empty() => Some((k, d.items.len())),
            _ => None,
        })
        .flat_map(|(k, n)| (0..n).map(move |i| (k, i)))
        .collect()
}

/// Removes item `n` of the declaration at `k` (the declaration with its last item).
fn remove_item(list: &mut Vec<Stmt>, k: usize, n: usize) -> VarItem {
    let StmtKind::Var(d) = &mut list[k].kind else {
        unreachable!("a declaration")
    };
    let item = d.items.remove(n);
    if d.items.is_empty() {
        list.remove(k);
    }
    item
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
        while self.sink(list) || self.forward(list) {
            self.count += 1;
        }
    }

    /// One sinking; whether it happened.
    fn sink(&self, list: &mut Vec<Stmt>) -> bool {
        for (k, n) in items(list) {
            let StmtKind::Var(d) = &list[k].kind else {
                unreachable!("a declaration")
            };
            let item = &d.items[n];
            let x = item.name.name.clone();
            if !item.init.as_ref().is_some_and(literal) || self.masking.contains(&x) {
                continue;
            }
            // The first mention after it assigns it a value that does not read it.
            let Some(j) = (k + 1..list.len()).find(|&j| Names::of_stmt(&list[j]).count(&x) > 0)
            else {
                continue;
            };
            let Some(e) = plain_assign(&list[j], &x) else {
                continue;
            };
            if Names::of_expr(e).count(&x) > 0 {
                continue;
            }
            let (e, span, kind) = (e.clone(), list[j].span, d.kind.clone());
            list[j] = Stmt {
                kind: StmtKind::Var(VarDecl {
                    annotations: Vec::new(),
                    kind,
                    items: vec![VarItem {
                        init: Some(e),
                        ..item.clone()
                    }],
                }),
                span,
            };
            remove_item(list, k, n);
            return true;
        }
        false
    }

    /// One forwarding; whether it happened.
    fn forward(&self, list: &mut Vec<Stmt>) -> bool {
        for (k, n) in items(list) {
            let StmtKind::Var(d) = &list[k].kind else {
                unreachable!("a declaration")
            };
            let d = d.clone();
            let item = &d.items[n];
            let x = &item.name.name;
            let Some(e) = &item.init else { continue };
            if !matches!(d.kind, DeclKind::Var(_)) || !reads_only(e) || self.masking.contains(x) {
                continue;
            }
            // Mentioned nowhere else in the declaration, exactly once after it.
            let others = d.items.iter().enumerate().filter(|(i, _)| *i != n);
            if others
                .map(|(_, i)| i.init.as_ref().map_or(0, |v| Names::of_expr(v).count(x)))
                .sum::<usize>()
                > 0
            {
                continue;
            }
            let counts: Vec<usize> = list[k + 1..]
                .iter()
                .map(|s| Names::of_stmt(s).count(x))
                .collect();
            let (Some(at), 1) = (
                counts.iter().position(|&c| c > 0),
                counts.iter().sum::<usize>(),
            ) else {
                continue;
            };
            let j = k + 1 + at;
            // Nothing up to the use changes what `e` reads.
            let mut fx = Effects::default();
            for s in &mut list[k + 1..=j] {
                fx.visit_stmt(s);
            }
            if Names::of_expr(e).0.keys().any(|r| fx.written.contains(r))
                || (shared(e, self.locals) && (fx.calls || fx.places))
            {
                continue;
            }
            let mut put = Put {
                name: x,
                value: e,
                loops: 0,
                done: false,
                refused: false,
            };
            let mut used = list[j].clone();
            put.visit_stmt(&mut used);
            if !put.done || put.refused {
                continue;
            }
            list[j] = used;
            remove_item(list, k, n);
            return true;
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
        let lp = usize::from(is_loop(s));
        self.loops += lp;
        walk_stmt(self, s);
        self.loops -= lp;
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if matches!(&e.kind, ExprKind::Ident(n) if n == self.name) {
            if self.loops > 0 {
                self.refused = true;
            } else {
                *e = self.value.clone();
                self.done = true;
            }
            return;
        }
        if written(e)
            .and_then(root)
            .is_some_and(|(n, _)| n == self.name)
        {
            self.refused = true;
        }
        walk_expr(self, e);
    }
}
