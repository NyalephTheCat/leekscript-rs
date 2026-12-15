//! Extension methods: `@extension function f(x, …)` is also called `x.f(…)`.
//!
//! `xs.sum()` becomes `sum(xs)`, `xs.where(f).sum()` becomes `sum(where(xs, f))`: a plain call
//! (an `o.m()` method call costs one operation more than a function call). The function's first
//! parameter is the receiver. The name may not be a method of a class of the program (the call
//! would be ambiguous); it hides a LeekScript 5 standard method of the same name. `x?.f()`
//! stays a method call.

use std::collections::HashSet;

use leekscript_syntax::ast::*;

use crate::compile::Error;
use crate::visit::*;

/// Rewrites the extension calls of `program`.
pub fn run(program: &mut Program) -> Vec<Error> {
    let mut errors = Vec::new();
    let mut extensions = HashSet::new();
    for s in &program.statements {
        if let StmtKind::Function(f) = &s.kind
            && f.annotations.iter().any(|a| a.name.name == "extension")
        {
            if f.params.is_empty() {
                errors.push(Error::new(
                    format!(
                        "@extension {}: the first parameter is the receiver",
                        f.name.name
                    ),
                    f.name.span,
                ));
            }
            extensions.insert(f.name.name.clone());
        }
    }
    if extensions.is_empty() {
        return errors;
    }
    for s in &program.statements {
        if let StmtKind::Class(c) = &s.kind {
            for m in &c.members {
                if let MemberKind::Method { name, .. } = &m.kind
                    && extensions.contains(&name.name)
                {
                    errors.push(Error::new(
                        format!(
                            "@extension {}: {}.{} has the same name",
                            name.name, c.name.name, name.name
                        ),
                        name.span,
                    ));
                }
            }
        }
    }
    if errors.is_empty() {
        walk_program(
            &mut Calls {
                extensions: &extensions,
            },
            program,
        );
    }
    errors
}

struct Calls<'a> {
    extensions: &'a HashSet<String>,
}

impl VisitMut for Calls<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        let ExprKind::Call { callee, args } = &mut e.kind else {
            return;
        };
        let ExprKind::Member {
            object,
            name,
            optional: false,
        } = &mut callee.kind
        else {
            return;
        };
        if !self.extensions.contains(&name.name) {
            return;
        }
        let receiver = std::mem::replace(
            object.as_mut(),
            Expr {
                kind: ExprKind::Null,
                span: name.span,
            },
        );
        let function = Expr {
            kind: ExprKind::Ident(name.name.clone()),
            span: name.span,
        };
        args.insert(0, receiver);
        **callee = function;
    }
}
