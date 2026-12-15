//! Copy forwarding of destructuring temporaries: a declaration of temporaries followed by their
//! copies gives the values to the copies directly.
//!
//! ```text
//! var __lsxD1_0 = e0, __lsxD1_1 = e1     integer a = e0
//! integer a = __lsxD1_0              →    integer b = e1
//! integer b = __lsxD1_1
//! ```
//!
//! Also the unsplit form: `var __lsxD1 = [e0, e1]` copied as `__lsxD1[0]`, `__lsxD1[1]`.
//!
//! Conditions: the declaration declares only [`crate::tuples::DESTRUCTURE`] temporaries (or one
//! holding an array literal), read nowhere else in the statements of its block: in the
//! statements right after it, each a declaration (one item) or an assignment (`=`) of one
//! temporary (element) to a variable, in declaration order. The values are evaluated in the same order. An assignment whose target a
//! later value may read (by name, or any call or function expression) stays after the values,
//! from its temporary.

use std::collections::HashSet;

use leekscript_syntax::ast::*;

use crate::tuples::DESTRUCTURE;
use crate::visit::*;

/// Applies the forwarding to `program`; the number of temporaries removed.
pub fn run(program: &mut Program) -> usize {
    let mut f = Forward { removed: 0 };
    f.list(&mut program.statements);
    f.removed
}

/// Names `e` reads, and whether it calls or makes a function.
#[derive(Default)]
struct Reads {
    names: HashSet<String>,
    opaque: bool,
}

impl VisitMut for Reads {
    fn visit_expr(&mut self, e: &mut Expr) {
        match &e.kind {
            ExprKind::Ident(n) => {
                self.names.insert(n.clone());
            }
            ExprKind::Call { .. } | ExprKind::Lambda(_) | ExprKind::Function(_) => {
                self.opaque = true
            }
            ExprKind::Unary {
                op: UnaryOp::New, ..
            } => self.opaque = true,
            _ => {}
        }
        walk_expr(self, e);
    }
}

/// A copy of a temporary: its target and form.
enum Copy {
    /// `T x = temp` (the declaration with its init taken).
    Declare(VarDecl),
    /// `x = temp`.
    Assign(String, Stmt),
}

struct Forward {
    removed: usize,
}

/// What a copy reads: temporary `name`, or element `index` of it.
#[derive(PartialEq)]
enum Source<'a> {
    Var(&'a str),
    Element(&'a str, usize),
}

impl Forward {
    /// The temporary (element) `s` copies.
    fn copy_of(s: &Stmt) -> Option<Source<'_>> {
        let e = match &s.kind {
            StmtKind::Var(d) if d.items.len() == 1 => d.items[0].init.as_ref()?,
            StmtKind::Expr(Expr {
                kind:
                    ExprKind::Binary {
                        op: BinaryOp::Assign,
                        left,
                        right,
                        ..
                    },
                ..
            }) if matches!(left.kind, ExprKind::Ident(_)) => right,
            _ => return None,
        };
        match &e.kind {
            ExprKind::Ident(n) => Some(Source::Var(n)),
            ExprKind::Index {
                target,
                index,
                optional: false,
            } => match (&target.kind, &index.kind) {
                (
                    ExprKind::Ident(n),
                    ExprKind::Number(NumberLit {
                        value: NumberValue::Integer(i),
                        negative: false,
                        ..
                    }),
                ) => Some(Source::Element(n, usize::try_from(*i).ok()?)),
                _ => None,
            },
            _ => None,
        }
    }

    fn list(&mut self, stmts: &mut Vec<Stmt>) {
        let mut input: Vec<Option<Stmt>> = std::mem::take(stmts).into_iter().map(Some).collect();
        let mut out: Vec<Stmt> = Vec::with_capacity(input.len());
        let mut k = 0;
        while k < input.len() {
            let Some(mut s) = input[k].take() else {
                k += 1;
                continue;
            };
            k += 1;
            self.visit_stmt(&mut s);
            // The temporaries and the sources their copies read.
            let temps: Option<(Vec<String>, bool)> = match &s.kind {
                StmtKind::Var(d)
                    if matches!(d.kind, DeclKind::Var(_))
                        && d.annotations.is_empty()
                        && d.items
                            .iter()
                            .all(|i| i.name.name.starts_with(DESTRUCTURE) && i.init.is_some()) =>
                {
                    let names = d.items.iter().map(|i| i.name.name.clone()).collect();
                    let array = d.items.len() == 1
                        && matches!(
                            d.items[0].init.as_ref().map(|e| &e.kind),
                            Some(ExprKind::Array(_))
                        );
                    Some((names, array))
                }
                _ => None,
            };
            let Some((names, array)) = temps else {
                out.push(s);
                continue;
            };
            let n = if array {
                match &s.kind {
                    StmtKind::Var(d) => match d.items[0].init.as_ref().map(|e| &e.kind) {
                        Some(ExprKind::Array(v)) => v.len(),
                        _ => 0,
                    },
                    _ => 0,
                }
            } else {
                names.len()
            };
            let source = |i: usize| {
                if array {
                    Source::Element(&names[0], i)
                } else {
                    Source::Var(&names[i])
                }
            };
            // The copies, in order, right after.
            let mut m = 0;
            while m < n
                && input
                    .get(k + m)
                    .and_then(|t| t.as_ref())
                    .is_some_and(|t| Self::copy_of(t) == Some(source(m)))
            {
                m += 1;
            }
            // Read nowhere else in the block.
            let mut reads = Reads::default();
            for t in input[k + m..].iter_mut().flatten() {
                reads.visit_stmt(t);
            }
            if m != n || names.iter().any(|t| reads.names.contains(t)) {
                out.push(s);
                continue;
            }
            let copies: Vec<Stmt> = input[k..k + m]
                .iter_mut()
                .filter_map(Option::take)
                .collect();
            k += m;
            let StmtKind::Var(d) = s.kind else {
                unreachable!()
            };
            let values: Vec<Expr> = if array {
                match d
                    .items
                    .into_iter()
                    .next()
                    .and_then(|i| i.init)
                    .map(|e| e.kind)
                {
                    Some(ExprKind::Array(v)) => v,
                    _ => unreachable!(),
                }
            } else {
                d.items
                    .into_iter()
                    .map(|i| i.init.unwrap_or_else(|| unreachable!()))
                    .collect()
            };
            // Temporaries kept for delayed writes.
            let temp = |i: usize| {
                if array {
                    format!("{}_{i}", names[0])
                } else {
                    names[i].clone()
                }
            };
            let mut reads: Vec<Reads> = values
                .iter()
                .map(|v| {
                    let mut r = Reads::default();
                    r.visit_expr(&mut v.clone());
                    r
                })
                .collect();
            let copies: Vec<Copy> = copies
                .into_iter()
                .map(|c| match c.kind {
                    StmtKind::Var(d) => Copy::Declare(d),
                    StmtKind::Expr(Expr {
                        kind: ExprKind::Binary { ref left, .. },
                        ..
                    }) => {
                        let ExprKind::Ident(n) = &left.kind else {
                            unreachable!()
                        };
                        Copy::Assign(n.clone(), c)
                    }
                    _ => unreachable!(),
                })
                .collect();
            let mut late = Vec::new();
            for (i, (value, copy)) in values.into_iter().zip(copies).enumerate() {
                let span = value.span;
                match copy {
                    Copy::Declare(mut d) => {
                        d.items[0].init = Some(value);
                        out.push(Stmt {
                            kind: StmtKind::Var(d),
                            span,
                        });
                        self.removed += 1;
                    }
                    Copy::Assign(target, mut c) => {
                        let read_later = reads[i + 1..]
                            .iter_mut()
                            .any(|r| r.opaque || r.names.contains(&target));
                        if read_later {
                            // Through its temporary.
                            out.push(Stmt {
                                kind: StmtKind::Var(VarDecl {
                                    annotations: Vec::new(),
                                    kind: d.kind.clone(),
                                    items: vec![VarItem {
                                        name: Ident {
                                            name: temp(i),
                                            span,
                                        },
                                        init: Some(value),
                                        span,
                                    }],
                                }),
                                span,
                            });
                            if let StmtKind::Expr(Expr {
                                kind: ExprKind::Binary { right, .. },
                                ..
                            }) = &mut c.kind
                            {
                                **right = Expr {
                                    kind: ExprKind::Ident(temp(i)),
                                    span,
                                };
                            }
                            late.push(c);
                        } else {
                            if let StmtKind::Expr(Expr {
                                kind: ExprKind::Binary { right, .. },
                                ..
                            }) = &mut c.kind
                            {
                                **right = value;
                            }
                            out.push(c);
                            self.removed += 1;
                        }
                    }
                }
            }
            out.extend(late);
        }
        *stmts = out;
    }
}

impl VisitMut for Forward {
    fn visit_block(&mut self, b: &mut Block) {
        self.list(&mut b.statements);
    }
}
