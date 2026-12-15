//! Comprehensions as statements: `[e for x in xs if c]` is parsed as an immediately called
//! function filling an array; where the comprehension is the first thing its statement
//! evaluates, it becomes statements before it (no function call):
//!
//! ```text
//! var ys = [x * x for x in xs if x > 0]   →   var ys = [];
//!                                              for (var x_1 in xs) {
//!                                                  if (x_1 > 0) { push(ys, x_1 * x_1); }
//!                                              }
//! ```
//!
//! Lifted: a `var` initialiser (the first item), the value of an assignment to a variable, of a
//! `return`, an `if` condition, and inside them the left operand of an operator or the first
//! argument of a call that is not a literal or a variable. Elsewhere (a loop condition, a
//! lambda, after a call) the function stays. The loop variables are renamed (they move to the
//! enclosing scope).

use std::collections::{HashMap, HashSet};

use leekscript_syntax::ast::*;

use crate::visit::*;

/// Prefix of the parser's comprehension results.
const RESULT: &str = "__lsxC";

/// Lifts the comprehensions of `program`; returns how many.
pub fn run(program: &mut Program) -> usize {
    let mut lift = Lift {
        taken: crate::scalars::words(program),
        lifted: 0,
    };
    lift.list(&mut program.statements);
    walk_program(&mut lift, program);
    lift.lifted
}

/// The body of a comprehension's function (`(function () { var __lsxCn = []; …; return
/// __lsxCn; })()`).
fn comprehension(e: &Expr) -> Option<&Block> {
    let ExprKind::Call { callee, args } = &e.kind else {
        return None;
    };
    let ExprKind::Paren(f) = &callee.kind else {
        return None;
    };
    let ExprKind::Function(f) = &f.kind else {
        return None;
    };
    let [first, _, last] = f.body.statements.as_slice() else {
        return None;
    };
    let StmtKind::Var(d) = &first.kind else {
        return None;
    };
    let [item] = d.items.as_slice() else {
        return None;
    };
    let ok = args.is_empty()
        && f.params.is_empty()
        && item.name.name.starts_with(RESULT)
        && matches!(&last.kind, StmtKind::Return(r)
            if matches!(&r.value, Some(Expr { kind: ExprKind::Ident(n), .. }) if *n == item.name.name));
    ok.then_some(&f.body)
}

fn pure(e: &Expr) -> bool {
    matches!(
        e.kind,
        ExprKind::Number(_)
            | ExprKind::String(_)
            | ExprKind::Bool(_)
            | ExprKind::Null
            | ExprKind::Ident(_)
    )
}

/// Replaces the comprehension `e` evaluates first by `Ident(name)`; returns its body.
fn extract(e: &mut Expr, name: &str) -> Option<Block> {
    if let Some(body) = comprehension(e) {
        let body = body.clone();
        e.kind = ExprKind::Ident(name.to_string());
        return Some(body);
    }
    match &mut e.kind {
        ExprKind::Paren(x) => extract(x, name),
        ExprKind::Unary {
            op: UnaryOp::Neg | UnaryOp::Not | UnaryOp::NotKeyword | UnaryOp::BitNot,
            operand,
            ..
        } => extract(operand, name),
        ExprKind::Binary {
            op, left, right, ..
        } => {
            if *op == BinaryOp::Assign {
                if matches!(left.kind, ExprKind::Ident(_)) {
                    extract(right, name)
                } else {
                    None
                }
            } else if op.is_assignment() {
                None
            } else {
                extract(left, name)
            }
        }
        ExprKind::Call { callee, args } if matches!(callee.kind, ExprKind::Ident(_)) => {
            first_of(args, name)
        }
        ExprKind::Array(xs) => first_of(xs, name),
        ExprKind::Member { object, .. } => extract(object, name),
        _ => None,
    }
}

fn first_of(xs: &mut [Expr], name: &str) -> Option<Block> {
    for x in xs {
        if let Some(b) = extract(x, name) {
            return Some(b);
        }
        if !pure(x) {
            return None;
        }
    }
    None
}

/// Whether `stmts` mention `name`.
fn mentions(stmts: &[Stmt], name: &str) -> bool {
    struct Find<'a>(&'a str, bool);
    impl VisitMut for Find<'_> {
        fn visit_expr(&mut self, e: &mut Expr) {
            if matches!(&e.kind, ExprKind::Ident(n) if n == self.0) {
                self.1 = true;
            }
            walk_expr(self, e);
        }
    }
    let mut f = Find(name, false);
    for s in &mut stmts.to_vec() {
        f.visit_stmt(s);
    }
    f.1
}

/// Renames variables (expressions and loop bindings).
struct Rename<'a>(&'a HashMap<String, String>);

impl VisitMut for Rename<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &mut s.kind {
            StmtKind::ForIn(f) => {
                for b in f.key.iter_mut().chain(std::iter::once(&mut f.value)) {
                    if let Some(n) = self.0.get(&b.name.name) {
                        b.name.name = n.clone();
                    }
                }
            }
            StmtKind::Var(d) => {
                for i in &mut d.items {
                    if let Some(n) = self.0.get(&i.name.name) {
                        i.name.name = n.clone();
                    }
                }
            }
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &e.kind
            && let Some(m) = self.0.get(n)
        {
            e.kind = ExprKind::Ident(m.clone());
        }
        walk_expr(self, e);
    }
}

struct Lift {
    taken: HashSet<String>,
    lifted: usize,
}

impl Lift {
    fn fresh(&mut self, base: &str) -> String {
        for k in 1.. {
            let n = format!("{base}_{k}");
            if self.taken.insert(n.clone()) {
                return n;
            }
        }
        unreachable!()
    }

    /// The statements of a comprehension `body` storing into `result`.
    fn statements(&mut self, body: Block, result: &str) -> Vec<Stmt> {
        let mut stmts = body.statements;
        stmts.pop();
        let mut renames = HashMap::new();
        if let StmtKind::Var(d) = &stmts[0].kind {
            renames.insert(d.items[0].name.name.clone(), result.to_string());
        }
        // The loop variables move to the enclosing scope: fresh names.
        let mut loops = Vec::new();
        collect_loops(&stmts[1], &mut loops);
        for l in loops {
            let n = self.fresh(&l);
            renames.insert(l, n);
        }
        let mut r = Rename(&renames);
        for s in &mut stmts {
            r.visit_stmt(s);
        }
        self.lifted += 1;
        stmts
    }

    /// Lifts the comprehensions of a statement list.
    fn list(&mut self, stmts: &mut Vec<Stmt>) {
        let mut k = 0;
        while k < stmts.len() {
            // `var ys = [… for …]`: the comprehension fills `ys`.
            if let StmtKind::Var(d) = &stmts[k].kind
                && matches!(d.kind, DeclKind::Var(_))
                && d.items.len() == 1
                && let Some(init) = &d.items[0].init
                && let Some(body) = comprehension(init)
                && !mentions(&body.statements, &d.items[0].name.name)
            {
                let name = d.items[0].name.name.clone();
                let body = body.clone();
                let lifted = self.statements(body, &name);
                let n = lifted.len();
                stmts.splice(k..=k, lifted);
                k += n;
                continue;
            }
            let name = self.fresh("comprehension");
            let body = match &mut stmts[k].kind {
                StmtKind::Var(d) => d.items[0].init.as_mut().and_then(|e| extract(e, &name)),
                StmtKind::Expr(e) => extract(e, &name),
                StmtKind::Return(r) => r.value.as_mut().and_then(|e| extract(e, &name)),
                StmtKind::If(i) => extract(&mut i.cond, &name),
                _ => None,
            };
            match body {
                Some(body) => {
                    let lifted = self.statements(body, &name);
                    let n = lifted.len();
                    stmts.splice(k..k, lifted);
                    // The statement again (another comprehension may now come first).
                    k += n;
                }
                None => {
                    self.taken.remove(&name);
                    k += 1;
                }
            }
        }
    }
}

fn collect_loops(s: &Stmt, out: &mut Vec<String>) {
    match &s.kind {
        StmtKind::ForIn(f) => {
            out.extend(f.key.iter().map(|b| b.name.name.clone()));
            out.push(f.value.name.name.clone());
            if let Body::Block(b) = &f.body {
                b.statements.iter().for_each(|s| collect_loops(s, out));
            }
        }
        StmtKind::If(i) => {
            if let Body::Block(b) = &i.then_body {
                b.statements.iter().for_each(|s| collect_loops(s, out));
            }
        }
        _ => {}
    }
}

impl VisitMut for Lift {
    fn visit_block(&mut self, b: &mut Block) {
        self.list(&mut b.statements);
        walk_block(self, b);
    }

    fn visit_body(&mut self, b: &mut Body) {
        if let Body::Single(s) = b {
            let mut stmts = vec![(**s).clone()];
            self.list(&mut stmts);
            if stmts.len() > 1 {
                *b = Body::Block(Block {
                    span: stmts[0].span,
                    statements: stmts,
                });
            }
        }
        walk_body(self, b);
    }
}
