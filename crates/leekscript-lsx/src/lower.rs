//! Lowering of the version-5-only syntax for a version 4 output.
//!
//! | v5 | v4 |
//! |---|---|
//! | `"a${x}b"` | `"a" + (x) + "b"` (what the v5 lexer itself expands it to) |
//! | `for coll body` (implicit `it`) | `for (var it in coll) body` |
//! | scope block `{ … }` | `if (true) { … }` (a constant condition costs nothing) |
//! | `match (s) { a, b => x, _ => y }` | `s == a \|\| s == b ? x : y` (`s` a variable or literal) |
//! | type parameters, `Box<T>` | removed; a type variable becomes `any` |
//! | type guard `-> p is T` | `-> boolean` |
//!
//! [`to_v5`] does the reverse for the standard library: lsx code calls library functions in
//! their free form (`push(a, x)`, `sqrt(x)`, valid in v4), which v5 removed in favour of
//! methods and namespaces; the v5 output calls the namespace form (`Array.push(a, x)`,
//! `Math.sqrt(x)`), which costs the same as the v4 free call (operations spec §2.4).
//!
//! `match` compares with loose equality in v5 and with `==` here: lsx requires patterns of the
//! subject's kind. Modules (`import`, `export`, `package`, `depends`) have no v4 form: lsx
//! programs use `include`, which the compiler bundles.

use leekscript_syntax::ast::*;
use leekscript_syntax::span::Span;

use crate::compile::Error;
use crate::visit::{VisitMut, walk_expr, walk_member, walk_program, walk_stmt};

/// Lowers `program` in place; returns what could not be lowered.
pub fn to_v4(program: &mut Program) -> Vec<Error> {
    let mut l = Lower {
        type_vars: Vec::new(),
        errors: Vec::new(),
    };
    walk_program(&mut l, program);
    l.errors
}

/// Rewrites the free calls of library functions v5 removed into their v5 form; returns the
/// calls that have none.
pub fn to_v5(program: &mut Program) -> Vec<Error> {
    let mut user: std::collections::HashSet<String> = std::collections::HashSet::new();
    for s in &program.statements {
        match &s.kind {
            StmtKind::Function(f) => {
                user.insert(f.name.name.clone());
            }
            StmtKind::Global(g) => user.extend(g.items.iter().map(|i| i.name.name.clone())),
            StmtKind::Class(c) => {
                user.insert(c.name.name.clone());
            }
            _ => {}
        }
    }
    let mut l = Stdlib5 {
        user,
        errors: Vec::new(),
    };
    walk_program(&mut l, program);
    l.errors
}

struct Stdlib5 {
    /// Top-level names the program declares (they shadow library functions).
    user: std::collections::HashSet<String>,
    errors: Vec<Error>,
}

impl VisitMut for Stdlib5 {
    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        let ExprKind::Call { callee, .. } = &mut e.kind else {
            return;
        };
        let ExprKind::Ident(name) = &callee.kind else {
            return;
        };
        if self.user.contains(name) {
            return;
        }
        use leekscript_runtime::stdlib::{Lookup, lookup};
        let span = callee.span;
        match lookup(name, 5) {
            Lookup::Removed {
                replacement: Some(r),
            } => {
                callee.kind = match r.split_once('.') {
                    Some((class, method)) => ExprKind::Member {
                        object: Box::new(Expr {
                            kind: ExprKind::Ident(class.into()),
                            span,
                        }),
                        name: ident(method, span),
                        optional: false,
                    },
                    None => ExprKind::Ident(r),
                };
            }
            Lookup::Removed { replacement: None } => self
                .errors
                .push(Error::new(format!("{name} has no LeekScript 5 form"), span)),
            _ => {}
        }
    }
}

struct Lower {
    /// Type variables in scope (function and class type parameters).
    type_vars: Vec<Vec<String>>,
    errors: Vec<Error>,
}

impl Lower {
    fn is_type_var(&self, name: &str) -> bool {
        self.type_vars.iter().flatten().any(|v| v == name)
    }
}

fn any_type(span: Span) -> TypeExpr {
    TypeExpr {
        kind: TypeKind::Named("any".into()),
        span,
    }
}

fn ident(name: &str, span: Span) -> Ident {
    Ident {
        name: name.into(),
        span,
    }
}

impl VisitMut for Lower {
    fn visit_type(&mut self, t: &mut TypeExpr) {
        match &mut t.kind {
            TypeKind::Named(n) if self.is_type_var(n) => *t = any_type(t.span),
            TypeKind::Generic { name, .. } => {
                t.kind = TypeKind::Named(std::mem::take(name));
            }
            TypeKind::Array(Some(x)) | TypeKind::Set(Some(x)) | TypeKind::Nullable(x) => {
                self.visit_type(x)
            }
            TypeKind::Map(Some((k, v))) => {
                self.visit_type(k);
                self.visit_type(v);
            }
            TypeKind::Function { params, ret, .. } => {
                for p in params {
                    self.visit_type(p);
                }
                if let Some(r) = ret {
                    self.visit_type(r);
                }
            }
            TypeKind::Union(list) => {
                for x in list {
                    self.visit_type(x);
                }
            }
            _ => {}
        }
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        if let MemberKind::Method { ret, guard, .. } = &mut m.kind
            && let Some((p, _)) = guard.take()
        {
            *ret = Some(TypeExpr {
                kind: TypeKind::Named("boolean".into()),
                span: p.span,
            });
        }
        walk_member(self, m);
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        let span = s.span;
        match &mut s.kind {
            StmtKind::ForIt(f) => {
                let iterable = std::mem::replace(
                    &mut f.iterable,
                    Expr {
                        kind: ExprKind::Null,
                        span,
                    },
                );
                let body = std::mem::replace(&mut f.body, Body::Empty(span));
                s.kind = StmtKind::ForIn(Box::new(ForInStmt {
                    key: None,
                    value: ForBinding {
                        decl: ForDecl::Var(f.for_span),
                        reference: None,
                        name: ident("it", f.for_span),
                    },
                    iterable,
                    body,
                }));
            }
            StmtKind::Block(b) => {
                let block = std::mem::replace(
                    b,
                    Block {
                        statements: Vec::new(),
                        span,
                    },
                );
                s.kind = StmtKind::If(IfStmt {
                    cond: Expr {
                        kind: ExprKind::Bool(true),
                        span,
                    },
                    then_body: Body::Block(block),
                    else_branch: None,
                });
            }
            StmtKind::Function(f) => {
                self.type_vars
                    .push(f.type_params.drain(..).map(|i| i.name).collect());
                if let Some(ReturnSpec::Guard { param, .. }) = &f.ret {
                    f.ret = Some(ReturnSpec::Type(TypeExpr {
                        kind: TypeKind::Named("boolean".into()),
                        span: param.span,
                    }));
                }
                walk_stmt(self, s);
                self.type_vars.pop();
                return;
            }
            StmtKind::Class(c) => {
                self.type_vars
                    .push(c.type_params.drain(..).map(|i| i.name).collect());
                walk_stmt(self, s);
                self.type_vars.pop();
                return;
            }
            StmtKind::Import(_)
            | StmtKind::Export(_)
            | StmtKind::Package(_)
            | StmtKind::Depends(_) => {
                self.errors.push(Error::new(
                    "modules have no LeekScript 4 form: use include",
                    span,
                ));
                return;
            }
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        let span = e.span;
        match &mut e.kind {
            ExprKind::Template(parts) => {
                let mut acc: Option<Expr> = None;
                for p in parts.drain(..) {
                    let x = match p {
                        TemplatePart::Text(s, sp) => Expr {
                            kind: ExprKind::String(s),
                            span: sp,
                        },
                        TemplatePart::Expr(x) => x,
                    };
                    acc = Some(match acc {
                        None => x,
                        Some(left) => Expr {
                            span: left.span.to(x.span),
                            kind: ExprKind::Binary {
                                op: BinaryOp::Add,
                                op_span: Span::empty(x.span.start as usize),
                                left: Box::new(left),
                                right: Box::new(x),
                            },
                        },
                    });
                }
                if let Some(a) = acc {
                    *e = Expr {
                        kind: ExprKind::Paren(Box::new(a)),
                        span,
                    };
                }
            }
            ExprKind::Match(m) => {
                if !matches!(
                    m.subject.kind,
                    ExprKind::Ident(_)
                        | ExprKind::This
                        | ExprKind::Number(_)
                        | ExprKind::String(_)
                        | ExprKind::Bool(_)
                        | ExprKind::Null
                ) {
                    self.errors.push(Error::new(
                        "match on a computed value: assign it to a variable first (LeekScript 4 has no match)",
                        m.subject.span,
                    ));
                    return;
                }
                let subject = m.subject.clone();
                let mut result = Expr {
                    kind: ExprKind::Null,
                    span,
                };
                // Arms after a `_` are never reached.
                let arms: Vec<&MatchArm> = {
                    let mut v = Vec::new();
                    for a in &m.arms {
                        v.push(a);
                        if a.patterns.is_none() {
                            break;
                        }
                    }
                    v
                };
                for arm in arms.into_iter().rev() {
                    result = match &arm.patterns {
                        None => arm.value.clone(),
                        Some(ps) => {
                            let mut cond: Option<Expr> = None;
                            for p in ps {
                                let test = Expr {
                                    span: p.span,
                                    kind: ExprKind::Binary {
                                        op: BinaryOp::Eq,
                                        op_span: Span::empty(p.span.start as usize),
                                        left: Box::new(subject.clone()),
                                        right: Box::new(p.clone()),
                                    },
                                };
                                cond = Some(match cond {
                                    None => test,
                                    Some(c) => Expr {
                                        span: c.span.to(test.span),
                                        kind: ExprKind::Binary {
                                            op: BinaryOp::Or,
                                            op_span: Span::empty(test.span.start as usize),
                                            left: Box::new(c),
                                            right: Box::new(test),
                                        },
                                    },
                                });
                            }
                            match cond {
                                None => result,
                                Some(c) => Expr {
                                    span: arm.span,
                                    kind: ExprKind::Ternary {
                                        cond: Box::new(c),
                                        then: Box::new(arm.value.clone()),
                                        otherwise: Box::new(result),
                                    },
                                },
                            }
                        }
                    };
                }
                *e = Expr {
                    kind: ExprKind::Paren(Box::new(result)),
                    span,
                };
            }
            _ => {}
        }
    }
}
