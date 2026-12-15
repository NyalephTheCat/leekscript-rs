//! Small counted loops unrolled automatically: `for (var i = a; i < b; i++) body` with literal
//! bounds becomes `for (var i in unroll(a, b)) body` ([`crate::unroll`]) when that is cheap in
//! size: at most [`MAX_COPIES`] iterations and [`MAX_NODES`] expression nodes in all.
//!
//! The loop's 3 operations per iteration go (leekwars-bloom `docs/bench.md` Q5), and the index
//! becomes a literal in each copy (folding, `@comptime` calls, literal array indexes). Left as
//! loops: bodies that `break`, `continue` or `return` (anywhere), assign the index, declare a variable of
//! its name, or make a function (a closure would capture the index variable).

use leekscript_syntax::ast::*;

use crate::visit::*;

/// Most iterations unrolled automatically.
pub const MAX_COPIES: i64 = 8;

/// Most expression nodes of all the copies.
pub const MAX_NODES: i64 = 240;

/// Rewrites the qualifying loops of `program`; returns how many.
pub fn run(program: &mut Program) -> usize {
    let mut a = Auto { count: 0 };
    walk_program(&mut a, program);
    a.count
}

struct Auto {
    count: usize,
}

impl VisitMut for Auto {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        walk_stmt(self, s);
        if let Some((a, b)) = bounds(s) {
            let StmtKind::For(f) = &mut s.kind else {
                return;
            };
            let span = f.init.span;
            let num = |n: i64| Expr {
                kind: ExprKind::Number(NumberLit {
                    raw: n.to_string(),
                    negative: false,
                    value: NumberValue::Integer(n),
                }),
                span,
            };
            let iterable = Expr {
                kind: ExprKind::Call {
                    callee: Box::new(Expr {
                        kind: ExprKind::Ident(crate::unroll::NAME.to_string()),
                        span,
                    }),
                    args: vec![num(a), num(b)],
                },
                span,
            };
            let body = std::mem::replace(&mut f.body, Body::Empty(span));
            let value = ForBinding {
                decl: ForDecl::Var(span),
                reference: None,
                name: f.binding.name.clone(),
            };
            s.kind = StmtKind::ForIn(Box::new(ForInStmt {
                key: None,
                value,
                iterable,
                body,
            }));
            self.count += 1;
        }
    }
}

fn int(e: &Expr) -> Option<i64> {
    match &e.kind {
        ExprKind::Number(NumberLit {
            value: NumberValue::Integer(n),
            ..
        }) => Some(*n),
        ExprKind::Paren(x) => int(x),
        _ => None,
    }
}

/// `(a, b)` of a qualifying `for (var i = a; i < b; i++)` loop.
fn bounds(s: &Stmt) -> Option<(i64, i64)> {
    let StmtKind::For(f) = &s.kind else {
        return None;
    };
    if !matches!(f.binding.decl, ForDecl::Var(_)) || f.binding.reference.is_some() {
        return None;
    }
    let i = f.binding.name.name.as_str();
    let is_i = |e: &Expr| matches!(&e.kind, ExprKind::Ident(n) if n == i);
    let a = int(&f.init)?;
    let b = match &f.cond.kind {
        ExprKind::Binary {
            op: BinaryOp::Lt,
            left,
            right,
            ..
        } if is_i(left) => int(right)?,
        _ => return None,
    };
    let step = match &f.incr.kind {
        ExprKind::Postfix {
            op: PostfixOp::Inc,
            operand,
            ..
        }
        | ExprKind::Unary {
            op: UnaryOp::PreInc,
            operand,
            ..
        } => is_i(operand),
        ExprKind::Binary {
            op: BinaryOp::AddAssign,
            left,
            right,
            ..
        } => is_i(left) && int(right) == Some(1),
        _ => false,
    };
    let copies = b - a;
    if !step || !(1..=MAX_COPIES).contains(&copies) {
        return None;
    }
    let mut scan = Scan {
        index: i,
        ok: true,
        nodes: 0,
    };
    let mut body = f.body.clone();
    scan.visit_body(&mut body);
    (scan.ok && scan.nodes * copies <= MAX_NODES).then_some((a, b))
}

struct Scan<'a> {
    index: &'a str,
    ok: bool,
    nodes: i64,
}

impl VisitMut for Scan<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &s.kind {
            // A `return` copied would leave the next copies unreachable (a compile error).
            StmtKind::Break | StmtKind::Continue | StmtKind::Return(_) | StmtKind::Function(_) => {
                self.ok = false
            }
            StmtKind::Var(d) if d.items.iter().any(|i| i.name.name == self.index) => {
                self.ok = false
            }
            StmtKind::For(f) if f.binding.name.name == self.index => self.ok = false,
            StmtKind::ForIn(f)
                if f.value.name.name == self.index
                    || f.key.as_ref().is_some_and(|k| k.name.name == self.index) =>
            {
                self.ok = false
            }
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        self.nodes += 1;
        let target = match &e.kind {
            ExprKind::Binary { op, left, .. } if op.is_assignment() => Some(&**left),
            ExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::Ref,
                operand,
                ..
            }
            | ExprKind::Postfix { operand, .. } => Some(&**operand),
            _ => None,
        };
        if target.is_some_and(|t| matches!(&t.kind, ExprKind::Ident(n) if n == self.index))
            || matches!(e.kind, ExprKind::Lambda(_))
        {
            self.ok = false;
        }
        walk_expr(self, e);
    }
}
