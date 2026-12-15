//! A canonical text of a tree, to compare two trees for equality of meaning.
//!
//! Spans, comments and pragmas are dropped, parentheses unwrapped and every body of `if`,
//! `else` and loops braced: what the printer is allowed to change.

use leekscript_syntax::Program;
use leekscript_syntax::ast::*;

use crate::visit::{VisitMut, walk_body, walk_expr, walk_program};

/// The canonical text of `program` (see the module documentation).
pub fn canonical(program: &Program) -> String {
    let mut p = program.clone();
    p.comments.clear();
    p.pragmas.clear();
    walk_program(&mut Canon, &mut p);
    strip_spans(&format!("{:?}", p.statements))
}

struct Canon;

impl VisitMut for Canon {
    fn visit_expr(&mut self, e: &mut Expr) {
        while let ExprKind::Paren(inner) = &mut e.kind {
            let inner = std::mem::replace(
                inner.as_mut(),
                Expr {
                    kind: ExprKind::Null,
                    span: e.span,
                },
            );
            *e = inner;
        }
        walk_expr(self, e);
    }

    fn visit_body(&mut self, b: &mut Body) {
        let span = leekscript_syntax::Span::default();
        match b {
            Body::Single(s) => {
                let s = std::mem::replace(
                    s.as_mut(),
                    Stmt {
                        kind: StmtKind::Empty,
                        span,
                    },
                );
                *b = Body::Block(Block {
                    statements: vec![s],
                    span,
                });
            }
            Body::Empty(_) => {
                *b = Body::Block(Block {
                    statements: Vec::new(),
                    span,
                })
            }
            Body::Block(_) => {}
        }
        walk_body(self, b);
    }
}

/// Removes every `Span { start: …, end: … }` from a debug rendering.
fn strip_spans(s: &str) -> String {
    const PAT: &str = "Span { start: ";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(PAT) {
        out.push_str(&rest[..i]);
        out.push_str("Span");
        let after = &rest[i + PAT.len()..];
        match after.find('}') {
            Some(j) => rest = &after[j + 1..],
            None => {
                rest = after;
                break;
            }
        }
    }
    out.push_str(rest);
    out
}
