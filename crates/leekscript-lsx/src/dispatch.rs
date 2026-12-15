//! `match` in statement position as a `switch`.
//!
//! A v5 `match` pays every pattern whatever the subject (`cost(s) + Σ (1 + cost(p))`,
//! operations spec §2.4); the v4 lowering's ternary chain pays 2 per arm tested. A `switch`
//! whose labels are all integer literals (32-bit) or all string literals dispatches in constant
//! time: 1, plus 1 entering the case (§2.5; leekwars-bloom `docs/bench.md` Q8, Java-verified:
//! 3 against 12 for 12 arms). Both compare with loose equality (semantics §6.4), so
//!
//! ```text
//! x = match (s) { 1, 2 => a, 3 => b, _ => c }
//! switch (s) { case 1: case 2: x = a; break; case 3: x = b; break; default: x = c }
//! ```
//!
//! for `return match …` (no `break`), `x = match …` and compound assignments to a variable or a
//! field of a variable, `var x = match …` (one variable: `var x` then the switch), and a `match`
//! statement. Taken when it saves operations: P patterns against 2 for a return, 3 for an
//! assignment or a statement, 4 for a declaration. `_` is taken when no other arm matches,
//! wherever it is written (like `default`; checked on the Java generator); a `match` without
//! `_` gives null when nothing matches, which the `default` clause writes.

use std::collections::HashSet;

use leekscript_syntax::ast::*;
use leekscript_syntax::span::Span;

use crate::visit::*;

/// Rewrites the `match` statements of `program`; returns how many.
pub fn run(program: &mut Program) -> usize {
    let mut d = Dispatch { count: 0 };
    walk_program(&mut d, program);
    d.rewrite_all(&mut program.statements);
    d.count
}

struct Dispatch {
    count: usize,
}

impl VisitMut for Dispatch {
    fn visit_block(&mut self, b: &mut Block) {
        walk_block(self, b);
        self.rewrite_all(&mut b.statements);
    }

    fn visit_body(&mut self, b: &mut Body) {
        walk_body(self, b);
        if let Body::Single(s) = b {
            let span = s.span;
            let mut list = vec![std::mem::replace(
                s.as_mut(),
                Stmt {
                    kind: StmtKind::Empty,
                    span,
                },
            )];
            self.rewrite_all(&mut list);
            if list.len() == 1 {
                **s = list.pop().expect("one statement");
            } else {
                *b = Body::Block(Block {
                    statements: list,
                    span,
                });
            }
        }
    }
}

/// What the arms produce.
enum Sink {
    Return,
    /// `target op value`.
    Assign(BinaryOp, Expr),
    /// The value as a statement.
    Discard,
}

impl Dispatch {
    fn rewrite_all(&mut self, stmts: &mut Vec<Stmt>) {
        let mut out = Vec::with_capacity(stmts.len());
        for s in stmts.drain(..) {
            match self.rewrite(s) {
                Ok(new) => {
                    self.count += 1;
                    out.extend(new);
                }
                Err(s) => out.push(s),
            }
        }
        *stmts = out;
    }

    fn rewrite(&mut self, s: Stmt) -> Result<Vec<Stmt>, Stmt> {
        let span = s.span;
        match &s.kind {
            StmtKind::Return(ReturnStmt {
                value: Some(e),
                optional: false,
            }) => match &e.kind {
                ExprKind::Match(m) => build(m, Sink::Return, 2, span).map(|w| vec![w]).ok_or(s),
                _ => Err(s),
            },
            StmtKind::Expr(e) => match &e.kind {
                ExprKind::Match(m) => build(m, Sink::Discard, 3, span).map(|w| vec![w]).ok_or(s),
                ExprKind::Binary {
                    op, left, right, ..
                } if op.is_assignment() && simple_target(left) => match &right.kind {
                    ExprKind::Match(m) => build(m, Sink::Assign(*op, (**left).clone()), 3, span)
                        .map(|w| vec![w])
                        .ok_or(s),
                    _ => Err(s),
                },
                _ => Err(s),
            },
            StmtKind::Var(d) if d.items.len() == 1 && d.annotations.is_empty() => {
                let item = &d.items[0];
                let Some(Expr {
                    kind: ExprKind::Match(m),
                    ..
                }) = &item.init
                else {
                    return Err(s);
                };
                let target = Expr {
                    kind: ExprKind::Ident(item.name.name.clone()),
                    span: item.name.span,
                };
                let Some(switch) = build(m, Sink::Assign(BinaryOp::Assign, target), 4, span) else {
                    return Err(s);
                };
                let mut decl = d.clone();
                decl.items[0].init = None;
                Ok(vec![
                    Stmt {
                        kind: StmtKind::Var(decl),
                        span,
                    },
                    switch,
                ])
            }
            _ => Err(s),
        }
    }
}

/// A variable, or a field of a variable or of `this`: evaluated the same once in a case.
fn simple_target(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Ident(_) => true,
        ExprKind::Member {
            object,
            optional: false,
            ..
        } => matches!(object.kind, ExprKind::Ident(_) | ExprKind::This),
        _ => false,
    }
}

/// The constant-dispatch label kind of `e`: `Some(true)` integer (32-bit), `Some(false)`
/// string, with its key for duplicates.
fn label(e: &Expr) -> Option<(bool, String)> {
    match &e.kind {
        ExprKind::Number(NumberLit {
            value: NumberValue::Integer(i),
            ..
        }) if i32::try_from(*i).is_ok() => Some((true, i.to_string())),
        ExprKind::String(s) => Some((false, s.value.clone())),
        _ => None,
    }
}

/// The switch for `m` when its patterns allow constant dispatch and they number more than
/// `overhead`.
fn build(m: &MatchExpr, sink: Sink, overhead: usize, span: Span) -> Option<Stmt> {
    // The patterned arms in order, then the first `_`.
    let mut arms: Vec<&MatchArm> = m.arms.iter().filter(|a| a.patterns.is_some()).collect();
    arms.extend(m.arms.iter().find(|a| a.patterns.is_none()));
    let mut kind = None;
    let mut seen = HashSet::new();
    let mut patterns = 0;
    for a in &arms {
        for p in a.patterns.iter().flatten() {
            let (int, key) = label(p)?;
            if *kind.get_or_insert(int) != int || !seen.insert(key) {
                return None;
            }
            patterns += 1;
        }
    }
    if patterns <= overhead {
        return None;
    }
    let body = |value: Expr, last: bool| -> Vec<Stmt> {
        let vspan = value.span;
        let mut out = vec![Stmt {
            kind: match &sink {
                Sink::Return => StmtKind::Return(ReturnStmt {
                    value: Some(value),
                    optional: false,
                }),
                Sink::Assign(op, target) => StmtKind::Expr(Expr {
                    kind: ExprKind::Binary {
                        op: *op,
                        op_span: Span::empty(vspan.start as usize),
                        left: Box::new(target.clone()),
                        right: Box::new(value),
                    },
                    span: vspan,
                }),
                Sink::Discard => StmtKind::Expr(value),
            },
            span: vspan,
        }];
        if !last && !matches!(sink, Sink::Return) {
            out.push(Stmt {
                kind: StmtKind::Break,
                span: vspan,
            });
        }
        out
    };
    let has_default = arms.last().is_some_and(|a| a.patterns.is_none());
    let mut clauses = Vec::new();
    let n = arms.len();
    for (i, a) in arms.iter().enumerate() {
        let labels = match &a.patterns {
            Some(ps) => ps.iter().map(|p| SwitchLabel::Case(p.clone())).collect(),
            None => vec![SwitchLabel::Default(a.span)],
        };
        clauses.push(SwitchClause {
            labels,
            body: body(a.value.clone(), i + 1 == n && has_default),
            span: a.span,
        });
    }
    if !has_default {
        clauses.push(SwitchClause {
            labels: vec![SwitchLabel::Default(span)],
            body: body(
                Expr {
                    kind: ExprKind::Null,
                    span,
                },
                true,
            ),
            span,
        });
    }
    Some(Stmt {
        kind: StmtKind::Switch(SwitchStmt {
            subject: m.subject.clone(),
            clauses,
        }),
        span,
    })
}
