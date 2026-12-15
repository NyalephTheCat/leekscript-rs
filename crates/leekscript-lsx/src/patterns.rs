//! Pattern rewrites: idioms replaced by a cheaper equivalent.
//!
//! * Push loops: `var a = []` (or `a = []`) right before
//!   `for (var i = 0; i < N; i++) push(a, v)` (also `a.push(v)`, `a += v`), with `N` a
//!   non-negative integer literal and `v` a scalar literal, becomes `fill(a, v, N)`
//!   (`Array.fill` in v5, where `push` is `Array.push`): about
//!   one operation an element against five (leekwars-bloom `docs/bench.md` Q5). `fill`
//!   extends the empty array to `N` elements, each `v`. Not for array or object values: the
//!   loop pushes distinct ones, `fill` would share one.
//! * Identities on integers: `x + 0`, `0 + x`, `x - 0`, `x * 1`, `1 * x`, `x | 0`, `0 | x`,
//!   `x ^ 0`, `0 ^ x`, `x << 0`, `x >> 0`, `x >>> 0` → `x` when `x` is statically an integer
//!   (on a string `+ 0` appends, on reals `-0.0 + 0` is `0.0`): one operation each. Inlining
//!   and unrolling leave them (`i + 12 * l` with `i` = 0).

use std::collections::HashSet;

use leekscript_analysis::{Analysis, Binding, NodeId, Type, VarId};
use leekscript_syntax::ast::*;
use leekscript_syntax::span::Span;

use crate::visit::*;

/// Rewrites `program`'s patterns; returns how many.
pub fn run(program: &mut Program, a: &Analysis, v5: bool) -> usize {
    let ints = integer_locals(program, a);
    let mut p = Patterns {
        a,
        v5,
        count: 0,
        ints: &ints,
    };
    walk_program(&mut p, program);
    p.rewrite(&mut program.statements);
    p.count
}

struct Patterns<'a> {
    a: &'a Analysis,
    v5: bool,
    count: usize,
    /// Untyped locals that only ever hold integers.
    ints: &'a HashSet<VarId>,
}

impl Patterns<'_> {
    fn integer(&self, e: &Expr) -> bool {
        is_integer(self.a, self.ints, e)
    }
}

/// Whether `e` is always an integer: a literal, statically one, an inferred integer local,
/// or integer arithmetic (`/` excepted) on such.
fn is_integer(a: &Analysis, ints: &HashSet<VarId>, e: &Expr) -> bool {
    if matches!(a.types.get(&NodeId::of(e)), Some(Type::Int)) {
        return true;
    }
    let integer = |x: &Expr| is_integer(a, ints, x);
    match &e.kind {
        ExprKind::Number(NumberLit {
            value: NumberValue::Integer(_),
            ..
        }) => true,
        ExprKind::Paren(x) => integer(x),
        ExprKind::Ident(_) => matches!(
            a.bindings.get(&NodeId::of(e)),
            Some(Binding::Local(v)) if ints.contains(v)
        ),
        ExprKind::Binary {
            op:
                BinaryOp::Add
                | BinaryOp::Sub
                | BinaryOp::Mul
                | BinaryOp::IntDiv
                | BinaryOp::Mod
                | BinaryOp::BitAnd
                | BinaryOp::BitOr
                | BinaryOp::BitXor
                | BinaryOp::Shl
                | BinaryOp::Shr
                | BinaryOp::UShr,
            left,
            right,
            ..
        } => integer(left) && integer(right),
        ExprKind::Unary {
            op: UnaryOp::Neg | UnaryOp::BitNot,
            operand,
            ..
        } => integer(operand),
        _ => false,
    }
}

/// Untyped locals (and loop variables) whose every value is an integer: each initialiser,
/// assignment and compound update is integer arithmetic over integers and such locals (the
/// greatest set where that holds).
fn integer_locals(program: &mut Program, a: &Analysis) -> HashSet<VarId> {
    /// One round: the locals written something not (yet) known to be an integer.
    struct Writes<'a> {
        a: &'a Analysis,
        ints: &'a HashSet<VarId>,
        /// Locals written at all.
        written: HashSet<VarId>,
        /// Locals written a value that is not an integer.
        bad: HashSet<VarId>,
    }
    impl Writes<'_> {
        fn local(&self, e: &Expr) -> Option<VarId> {
            match (&e.kind, self.a.bindings.get(&NodeId::of(e))) {
                (ExprKind::Ident(_), Some(Binding::Local(v))) => Some(*v),
                (ExprKind::Paren(x), _) => self.local(x),
                _ => None,
            }
        }
        fn value(&mut self, v: VarId, e: Option<&Expr>) {
            self.written.insert(v);
            if !e.is_some_and(|e| is_integer(self.a, self.ints, e)) {
                self.bad.insert(v);
            }
        }
    }
    impl VisitMut for Writes<'_> {
        fn visit_stmt(&mut self, s: &mut Stmt) {
            match &s.kind {
                StmtKind::Var(d) => {
                    for i in &d.items {
                        if let Some(&v) = self.a.decls.get(&NodeId::of(i)) {
                            self.value(v, i.init.as_ref());
                        }
                    }
                }
                StmtKind::For(f) => {
                    if let Some(&v) = self.a.decls.get(&NodeId::of(&f.binding)) {
                        self.value(v, Some(&f.init));
                    }
                }
                StmtKind::ForIn(f) => {
                    for b in std::iter::once(&f.value).chain(f.key.as_ref()) {
                        if let Some(&v) = self.a.decls.get(&NodeId::of(b)) {
                            self.value(v, None);
                        }
                    }
                }
                _ => {}
            }
            walk_stmt(self, s);
        }

        fn visit_expr(&mut self, e: &mut Expr) {
            if let ExprKind::Binary {
                op, left, right, ..
            } = &e.kind
                && op.is_assignment()
                && let Some(v) = self.local(left)
            {
                use BinaryOp::*;
                let keeps = matches!(
                    op,
                    Assign
                        | AddAssign
                        | SubAssign
                        | MulAssign
                        | IntDivAssign
                        | ModAssign
                        | BitAndAssign
                        | BitOrAssign
                        | BitXorAssign
                        | ShlAssign
                        | ShrAssign
                        | UShrAssign
                );
                self.value(v, keeps.then_some(&**right));
            }
            walk_expr(self, e);
        }
    }
    let candidate = |v: &VarId| {
        a.vars.get(*v).is_some_and(|i| {
            i.declared.is_none()
                && !i.captured
                && matches!(
                    i.kind,
                    leekscript_analysis::VarKind::Local | leekscript_analysis::VarKind::Loop
                )
        })
    };
    let mut ints: HashSet<VarId> = (0..a.vars.len()).filter(|v| candidate(v)).collect();
    loop {
        let mut w = Writes {
            a,
            ints: &ints,
            written: HashSet::new(),
            bad: HashSet::new(),
        };
        walk_program(&mut w, program);
        let keep: HashSet<VarId> = ints
            .iter()
            .copied()
            .filter(|v| w.written.contains(v) && !w.bad.contains(v))
            .collect();
        if keep.len() == ints.len() {
            return ints;
        }
        ints = keep;
    }
}

impl Patterns<'_> {
    fn rewrite(&mut self, statements: &mut [Stmt]) {
        for i in 1..statements.len() {
            let Some(name) = fresh_array(&statements[i - 1]) else {
                continue;
            };
            if let Some((value, n)) = push_loop(self.a, &statements[i], &name) {
                let span = statements[i].span;
                statements[i] = Stmt {
                    kind: StmtKind::Expr(fill(&name, value, n, self.v5, span)),
                    span,
                };
                self.count += 1;
            }
        }
    }
}

impl VisitMut for Patterns<'_> {
    fn visit_block(&mut self, b: &mut Block) {
        walk_block(self, b);
        self.rewrite(&mut b.statements);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        let ExprKind::Binary {
            op, left, right, ..
        } = &e.kind
        else {
            return;
        };
        use BinaryOp::*;
        let integer = |x: &Expr| self.integer(x);
        let keep = match (op, int(left), int(right)) {
            (Add | BitOr | BitXor, Some(0), _) if integer(right) => Some(&**right),
            (Mul, Some(1), _) if integer(right) => Some(&**right),
            (Add | Sub | BitOr | BitXor | Shl | Shr | UShr, _, Some(0)) if integer(left) => {
                Some(&**left)
            }
            (Mul, _, Some(1)) if integer(left) => Some(&**left),
            _ => None,
        };
        if let Some(x) = keep {
            *e = x.clone();
            self.count += 1;
        }
    }
}

/// `var a = []` (one variable) or `a = []`: the name.
fn fresh_array(s: &Stmt) -> Option<String> {
    let empty = |e: &Expr| matches!(&e.kind, ExprKind::Array(xs) if xs.is_empty());
    match &s.kind {
        StmtKind::Var(d) => match d.items.as_slice() {
            [i] if i.init.as_ref().is_some_and(empty) => Some(i.name.name.clone()),
            _ => None,
        },
        StmtKind::Expr(Expr {
            kind:
                ExprKind::Binary {
                    op: BinaryOp::Assign,
                    left,
                    right,
                    ..
                },
            ..
        }) if empty(right) => match &left.kind {
            ExprKind::Ident(n) => Some(n.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// A scalar literal (one value, nothing shared).
fn scalar(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Number(_) | ExprKind::String(_) | ExprKind::Bool(_) | ExprKind::Null => true,
        ExprKind::Paren(x) => scalar(x),
        _ => false,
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

/// `for (var i = 0; i < N; i++) <push of v into name>`: `(v, N)`.
fn push_loop(a: &Analysis, s: &Stmt, name: &str) -> Option<(Expr, i64)> {
    let StmtKind::For(f) = &s.kind else {
        return None;
    };
    if matches!(f.binding.decl, ForDecl::None) || f.binding.reference.is_some() {
        return None;
    }
    let i = &f.binding.name.name;
    let is_i = |e: &Expr| matches!(&e.kind, ExprKind::Ident(n) if n == i);
    if int(&f.init) != Some(0) {
        return None;
    }
    let n = match &f.cond.kind {
        ExprKind::Binary {
            op: BinaryOp::Lt,
            left,
            right,
            ..
        } if is_i(left) => int(right).filter(|n| *n >= 0)?,
        _ => return None,
    };
    let step = match &f.incr.kind {
        ExprKind::Postfix { operand, .. } => is_i(operand) && postfix_inc(&f.incr),
        ExprKind::Unary {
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
    if !step {
        return None;
    }
    let body = match &f.body {
        Body::Block(b) => match b.statements.as_slice() {
            [s] => s,
            _ => return None,
        },
        Body::Single(s) => s,
        Body::Empty(_) => return None,
    };
    let StmtKind::Expr(e) = &body.kind else {
        return None;
    };
    let is_name = |e: &Expr| matches!(&e.kind, ExprKind::Ident(n) if n == name);
    let value = match &e.kind {
        // `push(a, v)` (the system function).
        ExprKind::Call { callee, args } => match (&callee.kind, args.as_slice()) {
            (ExprKind::Ident(f), [x, v])
                if f == "push"
                    && matches!(
                        a.bindings.get(&NodeId::of(&**callee)),
                        Some(Binding::System(_))
                    )
                    && is_name(x) =>
            {
                v
            }
            // `a.push(v)`: `a` holds the fresh array.
            (
                ExprKind::Member {
                    object,
                    name: m,
                    optional: false,
                },
                [v],
            ) if m.name == "push" && is_name(object) => v,
            // `Array.push(a, v)` (v5).
            (
                ExprKind::Member {
                    object,
                    name: m,
                    optional: false,
                },
                [x, v],
            ) if m.name == "push"
                && is_name(x)
                && matches!(
                    a.bindings.get(&NodeId::of(&**object)),
                    Some(Binding::BuiltinClass(c)) if c == "Array"
                ) =>
            {
                v
            }
            _ => return None,
        },
        ExprKind::Binary {
            op: BinaryOp::AddAssign,
            left,
            right,
            ..
        } if is_name(left) => right,
        _ => return None,
    };
    scalar(value).then(|| (value.clone(), n))
}

fn postfix_inc(e: &Expr) -> bool {
    matches!(
        e.kind,
        ExprKind::Postfix {
            op: PostfixOp::Inc,
            ..
        }
    )
}

/// `fill(name, value, n)` (`Array.fill(…)` in v5).
fn fill(name: &str, value: Expr, n: i64, v5: bool, span: Span) -> Expr {
    let ident = |s: &str| Expr {
        kind: ExprKind::Ident(s.to_string()),
        span,
    };
    Expr {
        kind: ExprKind::Call {
            callee: Box::new(if v5 {
                Expr {
                    kind: ExprKind::Member {
                        object: Box::new(ident("Array")),
                        name: Ident {
                            name: "fill".to_string(),
                            span,
                        },
                        optional: false,
                    },
                    span,
                }
            } else {
                ident("fill")
            }),
            args: vec![
                ident(name),
                value,
                Expr {
                    kind: ExprKind::Number(NumberLit {
                        raw: n.to_string(),
                        negative: false,
                        value: NumberValue::Integer(n),
                    }),
                    span,
                },
            ],
        },
        span,
    }
}
