//! `@memo` functions and static methods: results cached by argument.
//!
//! `@memo function f(a, b) { … }` keeps its results in nested maps keyed by the arguments, a
//! global `__lsxM_f_2` (a static of the class for a static method). The body starts with the
//! lookup, and every `return e` of the function itself (not of its lambdas) becomes
//! `return cache[a][b] = e`:
//!
//! ```text
//! var __lsxC1 = __lsxM_f_2[a]; if (__lsxC1 == null) { __lsxC1 = [:]; __lsxM_f_2[a] = __lsxC1 }
//! var __lsxR = __lsxC1[b]; if (__lsxR != null) return __lsxR;
//! ```
//!
//! A hit costs a few operations (map reads 2, comparisons, the declarations): memoise work
//! that costs more. A `null` result is not cached (computed again). Keys are compared like map
//! keys (numbers and strings by value, arrays and objects by identity).
//!
//! Lifetime: by default the cache is emptied at the start of every turn (a statement placed
//! first in the program: the top-level code runs each turn, globals keep their values);
//! `@memo("fight")` keeps it for the whole fight. A parameter assigned in the body would make
//! the key wrong: an error. Instance methods are refused (their result depends on the object).

use leekscript_syntax::ast::*;
use leekscript_syntax::{Program, Span};

use crate::compile::Error;
use crate::visit::{VisitMut, walk_expr, walk_stmt};

/// Rewrites the `@memo` declarations of `program`.
pub fn run(program: &mut Program) -> Vec<Error> {
    let mut errors = Vec::new();
    // Statements placed first: cache declarations, then the per-turn resets.
    let mut decls: Vec<Stmt> = Vec::new();
    let mut resets: Vec<Stmt> = Vec::new();
    for s in &mut program.statements {
        match &mut s.kind {
            StmtKind::Function(f) => {
                let Some(m) = take_memo(&mut f.annotations, &mut errors) else {
                    continue;
                };
                let cache = format!("__lsxM_{}_{}", f.name.name, f.params.len());
                let place = || id(&cache);
                match rewrite(&f.params, &mut f.body, place, f.name.span) {
                    Ok(()) => {
                        decls.push(global(&cache, !m.per_turn));
                        if m.per_turn {
                            resets.push(assign(place(), empty_map()));
                        }
                    }
                    Err(e) => errors.push(e),
                }
            }
            StmtKind::Class(c) => {
                let class = c.name.name.clone();
                let mut added = Vec::new();
                for member in &mut c.members {
                    let MemberKind::Method {
                        name, params, body, ..
                    } = &mut member.kind
                    else {
                        continue;
                    };
                    let Some(m) = take_memo(&mut member.annotations, &mut errors) else {
                        continue;
                    };
                    if member.static_span.is_none() {
                        errors.push(Error::new(
                            "@memo on an instance method: its result depends on the object (memoise a static method)",
                            name.span,
                        ));
                        continue;
                    }
                    let cache = format!("__lsxM_{}_{}", name.name, params.len());
                    let place = || member_of(id(&class), &cache);
                    match rewrite(params, body, place, name.span) {
                        Ok(()) => {
                            added.push(ClassMember {
                                annotations: Vec::new(),
                                access: None,
                                static_span: Some(Span::default()),
                                final_span: None,
                                kind: MemberKind::Field {
                                    ty: None,
                                    name: ident(&cache),
                                    init: Some(empty_map()),
                                },
                                span: Span::default(),
                            });
                            if m.per_turn {
                                resets.push(assign(place(), empty_map()));
                            }
                        }
                        Err(e) => errors.push(e),
                    }
                }
                added.append(&mut c.members);
                c.members = added;
            }
            _ => {}
        }
    }
    if !decls.is_empty() || !resets.is_empty() {
        decls.append(&mut resets);
        decls.append(&mut program.statements);
        program.statements = decls;
    }
    errors
}

struct Memo {
    per_turn: bool,
}

/// Removes `@memo` from `annotations` and reads its lifetime.
fn take_memo(annotations: &mut Vec<Annotation>, errors: &mut Vec<Error>) -> Option<Memo> {
    let i = annotations.iter().position(|a| a.name.name == "memo")?;
    let a = annotations.remove(i);
    let per_turn = match a.args.as_slice() {
        [] => true,
        [arg] => match &arg.value.kind {
            ExprKind::String(s) if s.value == "turn" => true,
            ExprKind::String(s) if s.value == "fight" => false,
            _ => {
                errors.push(Error::new(
                    "@memo takes \"turn\" (the default) or \"fight\"",
                    arg.value.span,
                ));
                true
            }
        },
        _ => {
            errors.push(Error::new("@memo takes one argument at most", a.span));
            true
        }
    };
    Some(Memo { per_turn })
}

/// Adds the lookup to `body` and the stores to its returns.
fn rewrite(
    params: &[Param],
    body: &mut Block,
    cache: impl Fn() -> Expr,
    at: Span,
) -> Result<(), Error> {
    let names: Vec<String> = params.iter().map(|p| p.name.name.clone()).collect();
    if let Some(p) = params
        .iter()
        .find(|p| p.default.is_some() || p.reference.is_some())
    {
        return Err(Error::new(
            "@memo: parameters with a default or a reference are not supported",
            p.span,
        ));
    }
    let mut check = Assigned {
        names: &names,
        found: None,
    };
    for s in &mut body.statements {
        check.visit_stmt(s);
    }
    if let Some((n, span)) = check.found {
        return Err(Error::new(
            format!("@memo: parameter {n} is assigned in the body (the cache key would be wrong)"),
            span,
        ));
    }
    // Keys: the arguments, or 0 without parameter.
    let keys: Vec<Expr> = if names.is_empty() {
        vec![int(0)]
    } else {
        names.iter().map(|n| id(n)).collect()
    };
    let mut prelude = Vec::new();
    // The map holding the last level.
    let mut level = cache();
    for (i, k) in keys[..keys.len() - 1].iter().enumerate() {
        let v = format!("__lsxC{}", i + 1);
        prelude.push(var(&v, index(level.clone(), k.clone())));
        prelude.push(Stmt {
            kind: StmtKind::If(IfStmt {
                cond: bin(BinaryOp::Ne, id(&v), expr(ExprKind::Null)).negate_identity(),
                then_body: Body::Block(Block {
                    statements: vec![
                        assign(id(&v), empty_map()),
                        assign(index(level.clone(), k.clone()), id(&v)),
                    ],
                    span: Span::default(),
                }),
                else_branch: None,
            }),
            span: Span::default(),
        });
        level = id(&v);
    }
    let last = keys[keys.len() - 1].clone();
    prelude.push(var("__lsxR", index(level.clone(), last.clone())));
    prelude.push(Stmt {
        kind: StmtKind::If(IfStmt {
            cond: bin(BinaryOp::Ne, id("__lsxR"), expr(ExprKind::Null)),
            then_body: Body::Single(Box::new(ret(Some(id("__lsxR"))))),
            else_branch: None,
        }),
        span: Span::default(),
    });
    let mut stores = Stores {
        place: index(level, last),
        at,
    };
    for s in &mut body.statements {
        stores.visit_stmt(s);
    }
    prelude.append(&mut body.statements);
    body.statements = prelude;
    Ok(())
}

/// `return e` → `return place = e` (not inside nested functions).
struct Stores {
    place: Expr,
    at: Span,
}

impl VisitMut for Stores {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Return(r) = &mut s.kind
            && !r.optional
            && let Some(v) = r.value.take()
        {
            let mut place = self.place.clone();
            place.span = self.at;
            r.value = Some(bin(BinaryOp::Assign, place, v));
            return;
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if matches!(e.kind, ExprKind::Lambda(_) | ExprKind::Function(_)) {
            return;
        }
        walk_expr(self, e);
    }
}

/// Finds an assignment to one of `names` (outside nested functions).
struct Assigned<'a> {
    names: &'a [String],
    found: Option<(String, Span)>,
}

impl VisitMut for Assigned<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if matches!(e.kind, ExprKind::Lambda(_) | ExprKind::Function(_)) {
            return;
        }
        let target = match &e.kind {
            ExprKind::Binary { op, left, .. } if op.is_assignment() => Some(&**left),
            ExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec,
                operand,
                ..
            } => Some(&**operand),
            ExprKind::Postfix {
                op: PostfixOp::Inc | PostfixOp::Dec,
                operand,
                ..
            } => Some(&**operand),
            _ => None,
        };
        if let Some(t) = target
            && let ExprKind::Ident(n) = &t.kind
            && self.names.contains(n)
            && self.found.is_none()
        {
            self.found = Some((n.clone(), t.span));
        }
        walk_expr(self, e);
    }
}

// -- builders ----------------------------------------------------------------------------------

trait NegateIdentity {
    /// `x != null` → `x == null`.
    fn negate_identity(self) -> Expr;
}

impl NegateIdentity for Expr {
    fn negate_identity(mut self) -> Expr {
        if let ExprKind::Binary { op, .. } = &mut self.kind {
            *op = BinaryOp::Eq;
        }
        self
    }
}

fn expr(kind: ExprKind) -> Expr {
    Expr {
        kind,
        span: Span::default(),
    }
}

fn ident(name: &str) -> Ident {
    Ident {
        name: name.into(),
        span: Span::default(),
    }
}

fn id(name: &str) -> Expr {
    expr(ExprKind::Ident(name.into()))
}

fn int(i: i64) -> Expr {
    expr(ExprKind::Number(NumberLit {
        raw: i.to_string(),
        negative: false,
        value: NumberValue::Integer(i),
    }))
}

fn empty_map() -> Expr {
    expr(ExprKind::Map(Vec::new()))
}

fn member_of(object: Expr, name: &str) -> Expr {
    expr(ExprKind::Member {
        object: Box::new(object),
        name: ident(name),
        optional: false,
    })
}

fn index(target: Expr, key: Expr) -> Expr {
    expr(ExprKind::Index {
        target: Box::new(target),
        index: Box::new(key),
        optional: false,
    })
}

fn bin(op: BinaryOp, left: Expr, right: Expr) -> Expr {
    expr(ExprKind::Binary {
        op,
        op_span: Span::default(),
        left: Box::new(left),
        right: Box::new(right),
    })
}

fn assign(place: Expr, value: Expr) -> Stmt {
    Stmt {
        kind: StmtKind::Expr(bin(BinaryOp::Assign, place, value)),
        span: Span::default(),
    }
}

fn ret(value: Option<Expr>) -> Stmt {
    Stmt {
        kind: StmtKind::Return(ReturnStmt {
            optional: false,
            value,
        }),
        span: Span::default(),
    }
}

fn var(name: &str, init: Expr) -> Stmt {
    Stmt {
        kind: StmtKind::Var(VarDecl {
            annotations: Vec::new(),
            kind: DeclKind::Var(Span::default()),
            items: vec![VarItem {
                name: ident(name),
                init: Some(init),
                span: Span::default(),
            }],
        }),
        span: Span::default(),
    }
}

/// `global name [= [:]]`.
fn global(name: &str, initialised: bool) -> Stmt {
    Stmt {
        kind: StmtKind::Global(GlobalDecl {
            annotations: Vec::new(),
            ty: None,
            items: vec![VarItem {
                name: ident(name),
                init: initialised.then(empty_map),
                span: Span::default(),
            }],
        }),
        span: Span::default(),
    }
}
