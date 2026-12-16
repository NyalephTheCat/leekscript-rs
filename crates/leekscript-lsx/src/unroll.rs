//! Loops unrolled at build time: `for (var i in unroll(…)) body`.
//!
//! An index loop costs 3 operations per iteration, `for in` 1 (leekwars-bloom `docs/bench.md`
//! Q5); an unrolled body costs none, and its index is a literal: indexes of `@scalars` arrays
//! ([`crate::scalars`]) become plain variables, `@comptime` calls on it are evaluated at build
//! time ([`crate::comptime`]), and arithmetic on it folds. The loop becomes one copy of the body
//! per value, the variable replaced by the value; a copy that declares variables gets a scope
//! block (`if (true) { … }` in a v4 output: free):
//!
//! | iterable | values |
//! |---|---|
//! | `unroll(n)` | `0`, …, `n - 1` |
//! | `unroll(a, b)` | `a`, …, `b - 1` |
//! | `unroll([x, y, z])` | the literals `x`, `y`, `z` (or arrays of literals: an inner `unroll(x)` loops over one) |
//! | `unroll(f(…))`, `f` `@comptime` | its result, evaluated at build time (with the functions, classes and the globals holding literals): a count or an array |
//!
//! With a key (`for (var k : var v in unroll(…))`), the key is the position. Bounds are
//! literals after `@define` substitution and folding. The body may not `break` or `continue`
//! the loop, nor declare a variable of the loop variable's name; at most [`MAX_COPIES`] copies.
//! `unroll` is reserved: a program may not declare a function of that name.

use leekscript_syntax::ast::*;
use leekscript_syntax::span::Span;

use crate::compile::Error;
use crate::define::{Fold, fold_statements, fold_value};
use crate::visit::*;

/// The reserved name.
pub const NAME: &str = "unroll";

/// Most copies of one loop body.
pub const MAX_COPIES: usize = 4096;

/// Unrolls the `unroll` loops of `program`.
pub fn run(program: &mut Program) -> Vec<Error> {
    let mut u = Unroll {
        errors: Vec::new(),
        decls: None,
    };
    for s in &program.statements {
        if let StmtKind::Function(f) = &s.kind
            && f.name.name == NAME
        {
            u.errors.push(Error::new(
                format!("`{NAME}` is reserved by lsx (loops unrolled at build time)"),
                f.name.span,
            ));
        }
    }
    if !u.errors.is_empty() {
        return u.errors;
    }
    // Bounds calling `@comptime` functions are evaluated with the functions and classes.
    let comptime = program.statements.iter().any(|s| {
        matches!(&s.kind, StmtKind::Function(f)
            if f.annotations.iter().any(|a| a.name.name == "comptime"))
    });
    if comptime {
        u.decls = Some(Program {
            statements: program
                .statements
                .iter()
                .filter(|s| {
                    (matches!(s.kind, StmtKind::Function(_) | StmtKind::Class(_))
                        || literal_global(s))
                        && !mentions_unroll(s)
                })
                .cloned()
                .map(|mut s| {
                    // (a global's type may be a class gone by now: a `@value` class's)
                    if let StmtKind::Global(g) = &mut s.kind {
                        g.ty = None;
                    }
                    s
                })
                .collect(),
            ..program.clone()
        });
    }
    // Top-down: an outer loop's copies give the inner loops their literal bounds.
    u.list(&mut program.statements);
    walk_program(&mut u, program);
    u.errors
}

struct Unroll {
    errors: Vec<Error>,
    /// The program's functions and classes, when some are `@comptime`.
    decls: Option<Program>,
}

impl VisitMut for Unroll {
    fn visit_block(&mut self, b: &mut Block) {
        self.list(&mut b.statements);
        walk_block(self, b);
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        // The clauses of a switch are statement lists too.
        if let StmtKind::Switch(sw) = &mut s.kind {
            for c in &mut sw.clauses {
                self.list(&mut c.body);
            }
        }
        walk_stmt(self, s);
    }

    fn visit_body(&mut self, b: &mut Body) {
        if let Body::Single(s) = b
            && is_unroll(s)
        {
            let span = s.span;
            let mut list = vec![std::mem::replace(
                s.as_mut(),
                Stmt {
                    kind: StmtKind::Empty,
                    span,
                },
            )];
            self.list(&mut list);
            *b = Body::Block(Block {
                statements: list,
                span,
            });
        }
        walk_body(self, b);
    }
}

/// For an editor's tree ([`crate::compile::editor`]): each `unroll` loop stays one loop, over
/// its bounds or values (`unroll(a, b)` → `for (var i = a; i < b; i++)`, `unroll(n)` from 0,
/// `unroll(xs)` → `for (var x in xs)`): the loop variable gets their type, and the names in
/// the bounds stay.
pub fn keep_loops(program: &mut Program) {
    struct Keep;
    impl VisitMut for Keep {
        fn visit_stmt(&mut self, s: &mut Stmt) {
            if let StmtKind::ForIn(f) = &mut s.kind
                && let ExprKind::Call { callee, args } = &mut f.iterable.kind
                && matches!(&callee.kind, ExprKind::Ident(n) if n == NAME)
            {
                let span = f.iterable.span;
                let mut args = std::mem::take(args);
                let values = args.len() == 1
                    && matches!(args[0].kind, ExprKind::Array(_) | ExprKind::Call { .. });
                if values || f.key.is_some() || args.is_empty() || args.len() > 2 {
                    f.iterable = match args.len() {
                        1 if values => args.remove(0),
                        _ => Expr {
                            kind: ExprKind::Array(args),
                            span,
                        },
                    };
                } else {
                    let bound = args.pop().expect("a bound");
                    let start = args.pop().unwrap_or_else(|| int_expr(0, span));
                    let name = f.value.name.clone();
                    let var = || Expr {
                        kind: ExprKind::Ident(name.name.clone()),
                        span: name.span,
                    };
                    let body = std::mem::replace(&mut f.body, Body::Empty(span));
                    s.kind = StmtKind::For(Box::new(ForStmt {
                        binding: ForBinding {
                            decl: f.value.decl.clone(),
                            reference: None,
                            name: name.clone(),
                        },
                        init: start,
                        cond: Expr {
                            kind: ExprKind::Binary {
                                op: BinaryOp::Lt,
                                op_span: span,
                                left: Box::new(var()),
                                right: Box::new(bound),
                            },
                            span,
                        },
                        incr: Expr {
                            kind: ExprKind::Postfix {
                                op: PostfixOp::Inc,
                                op_span: span,
                                operand: Box::new(var()),
                            },
                            span,
                        },
                        body,
                    }));
                }
            }
            walk_stmt(self, s);
        }
    }
    walk_program(&mut Keep, program);
}

/// Whether `s` holds an `unroll` loop (not expanded yet: left out of build-time evaluation).
fn mentions_unroll(s: &Stmt) -> bool {
    struct Find(bool);
    impl VisitMut for Find {
        fn visit_expr(&mut self, e: &mut Expr) {
            self.0 |= unroll_call(e).is_some();
            walk_expr(self, e);
        }
    }
    let mut f = Find(false);
    f.visit_stmt(&mut s.clone());
    f.0
}

fn is_unroll(s: &Stmt) -> bool {
    matches!(&s.kind, StmtKind::ForIn(f) if unroll_call(&f.iterable).is_some())
}

fn unroll_call(e: &Expr) -> Option<&[Expr]> {
    match &e.kind {
        ExprKind::Call { callee, args } => match &callee.kind {
            ExprKind::Ident(n) if n == NAME => Some(args),
            _ => None,
        },
        _ => None,
    }
}

/// `e` folded to a literal, if it becomes one.
pub(crate) fn literal(e: &Expr) -> Option<Expr> {
    let mut e = e.clone();
    Fold {
        arith: true,
        folded: 0,
    }
    .visit_expr(&mut e);
    if let Some(f) = fold_value(&e) {
        e = f;
    }
    while let ExprKind::Paren(x) = e.kind {
        e = *x;
    }
    matches!(
        e.kind,
        ExprKind::Number(_) | ExprKind::String(_) | ExprKind::Bool(_) | ExprKind::Null
    )
    .then_some(e)
}

/// A global whose items all hold literals (or arrays of them): bounds may read it.
fn literal_global(s: &Stmt) -> bool {
    matches!(&s.kind, StmtKind::Global(g)
        if g.items.iter().all(|i| i.init.as_ref().is_some_and(|e| literal_value(e).is_some())))
}

/// A literal, or an array of them (nested arrays too): a value an unrolled copy may hold.
fn literal_value(e: &Expr) -> Option<Expr> {
    match &e.kind {
        ExprKind::Array(items) => Some(Expr {
            kind: ExprKind::Array(items.iter().map(literal_value).collect::<Option<_>>()?),
            span: e.span,
        }),
        ExprKind::Paren(x) => literal_value(x),
        _ => literal(e),
    }
}

fn int(e: &Expr) -> Option<i64> {
    match literal(e)?.kind {
        ExprKind::Number(NumberLit {
            value: NumberValue::Integer(i),
            ..
        }) => Some(i),
        _ => None,
    }
}

fn int_expr(i: i64, span: Span) -> Expr {
    crate::comptime::number(
        i.unsigned_abs().to_string(),
        i < 0,
        NumberValue::Integer(i),
        span,
    )
}

impl Unroll {
    fn list(&mut self, stmts: &mut Vec<Stmt>) {
        // Spliced copies bring their inner loops into this list: until none is left (a loop
        // kept on error stops it).
        let errors = self.errors.len();
        while stmts.iter().any(is_unroll) && self.errors.len() == errors {
            self.list_once(stmts);
        }
    }

    fn list_once(&mut self, stmts: &mut Vec<Stmt>) {
        let mut out = Vec::with_capacity(stmts.len());
        for s in stmts.drain(..) {
            if !is_unroll(&s) {
                out.push(s);
                continue;
            }
            let span = s.span;
            let StmtKind::ForIn(f) = s.kind else {
                unreachable!()
            };
            match self.expand(&f, span) {
                Some(copies) => out.extend(copies),
                None => out.push(Stmt {
                    kind: StmtKind::ForIn(f),
                    span,
                }),
            }
        }
        *stmts = out;
    }

    /// `e` computed at build time by the `@comptime` functions, if it calls one.
    fn evaluate(&mut self, e: &Expr) -> Option<Expr> {
        let decls = self.decls.as_ref()?;
        match crate::comptime::evaluate_expr(decls, e) {
            Ok(v) => Some(v),
            Err(m) => {
                self.errors.push(Error::new(
                    format!("unroll: evaluating the bound: {m}"),
                    e.span,
                ));
                None
            }
        }
    }

    fn values(&mut self, args: &[Expr], span: Span) -> Option<Vec<Expr>> {
        let range = |a: i64, b: i64| (a..b).map(|i| int_expr(i, span)).collect::<Vec<_>>();
        // (folded first: `g[1]` of a copy's `[k, [w, …]]` is its list)
        let folded: Vec<Expr> = args
            .iter()
            .map(|a| {
                let mut a = a.clone();
                Fold {
                    arith: true,
                    folded: 0,
                }
                .visit_expr(&mut a);
                a
            })
            .collect();
        let args = &folded[..];
        // A bound computed by `@comptime` functions: a count or a list of values.
        let evaluated;
        let args = match args {
            [x] if literal(x).is_none()
                && matches!(x.kind, ExprKind::Call { .. })
                && self.decls.is_some() =>
            {
                let errors = self.errors.len();
                match self.evaluate(x) {
                    Some(v) => {
                        evaluated = [v];
                        &evaluated[..]
                    }
                    None if self.errors.len() > errors => return None,
                    None => args,
                }
            }
            _ => args,
        };
        let values = match args {
            [x] if matches!(x.kind, ExprKind::Array(_)) => {
                let ExprKind::Array(items) = &x.kind else {
                    unreachable!()
                };
                let mut v = Vec::new();
                for it in items {
                    match literal_value(it) {
                        Some(l) => v.push(l),
                        None => {
                            self.errors.push(Error::new(
                                "unroll([…]): the values must be literals (or arrays of them)",
                                it.span,
                            ));
                            return None;
                        }
                    }
                }
                v
            }
            [n] => match int(n) {
                Some(n) if n >= 0 => range(0, n),
                _ => {
                    self.errors.push(Error::new(
                        "unroll(n): n must be a literal integer ≥ 0",
                        n.span,
                    ));
                    return None;
                }
            },
            [a, b] => match (int(a), int(b)) {
                (Some(a), Some(b)) => range(a, b.max(a)),
                _ => {
                    self.errors.push(Error::new(
                        "unroll(a, b): the bounds must be literal integers",
                        span,
                    ));
                    return None;
                }
            },
            _ => {
                self.errors.push(Error::new(
                    "unroll takes a count, two bounds or an array of literals",
                    span,
                ));
                return None;
            }
        };
        if values.len() > MAX_COPIES {
            self.errors.push(Error::new(
                format!("unroll: {} copies (at most {MAX_COPIES})", values.len()),
                span,
            ));
            return None;
        }
        Some(values)
    }

    fn expand(&mut self, f: &ForInStmt, span: Span) -> Option<Vec<Stmt>> {
        let args = unroll_call(&f.iterable).expect("an unroll loop");
        let values = self.values(args, f.iterable.span)?;
        let name = f.value.name.name.clone();
        let key = f.key.as_ref().map(|k| k.name.name.clone());
        let mut check = Check {
            names: [Some(name.clone()), key.clone()]
                .into_iter()
                .flatten()
                .collect(),
            depth: 0,
            bad: None,
        };
        let mut probe = f.body.clone();
        check.visit_body(&mut probe);
        if let Some((what, at)) = check.bad {
            self.errors.push(Error::new(format!("unroll: {what}"), at));
            return None;
        }
        let mut out = Vec::with_capacity(values.len());
        for (i, v) in values.into_iter().enumerate() {
            let mut body = f.body.clone();
            let mut sub = Subst {
                name: &name,
                value: &v,
                key: key.as_deref(),
                index: int_expr(i as i64, span),
            };
            sub.visit_body(&mut body);
            let mut statements = match body {
                Body::Block(b) => b.statements,
                Body::Single(s) => vec![*s],
                Body::Empty(_) => Vec::new(),
            };
            let mut fold = Fold {
                arith: true,
                folded: 0,
            };
            for s in &mut statements {
                fold.visit_stmt(s);
            }
            fold_statements(&mut statements);
            if statements.is_empty() {
                continue;
            }
            // A copy declaring nothing needs no scope of its own.
            if !statements.iter().any(|s| {
                matches!(
                    s.kind,
                    StmtKind::Var(_) | StmtKind::Function(_) | StmtKind::Class(_)
                )
            }) {
                out.extend(statements);
                continue;
            }
            out.push(Stmt {
                kind: StmtKind::Block(Block { statements, span }),
                span,
            });
        }
        Some(out)
    }
}

/// Finds what the body may not do: `break`/`continue` of the unrolled loop, a declaration of
/// the loop variable's name.
struct Check {
    names: Vec<String>,
    /// Loops (and switches, for `break`) entered inside the body.
    depth: usize,
    bad: Option<(String, Span)>,
}

impl VisitMut for Check {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &s.kind {
            StmtKind::Break | StmtKind::Continue if self.depth == 0 => {
                self.bad
                    .get_or_insert(("the body may not break or continue the loop".into(), s.span));
            }
            StmtKind::Var(d) => {
                for i in &d.items {
                    if self.names.contains(&i.name.name) {
                        self.bad.get_or_insert((
                            format!("the body declares `{}` again", i.name.name),
                            i.span,
                        ));
                    }
                }
            }
            _ => {}
        }
        let nested = matches!(
            s.kind,
            StmtKind::While(_)
                | StmtKind::DoWhile(_)
                | StmtKind::For(_)
                | StmtKind::ForIn(_)
                | StmtKind::ForIt(_)
                | StmtKind::Switch(_)
        );
        if nested {
            self.depth += 1;
        }
        walk_stmt(self, s);
        if nested {
            self.depth -= 1;
        }
    }

    fn visit_expr(&mut self, e: &mut Expr) {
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
        if let Some(ExprKind::Ident(n)) = target.map(|t| &t.kind)
            && self.names.contains(n)
        {
            self.bad
                .get_or_insert((format!("the body assigns `{n}`"), e.span));
        }
        // Functions and lambdas: their own `break`s; parameters may shadow.
        let params: Vec<&str> = match &e.kind {
            ExprKind::Function(f) => f.params.iter().map(|p| p.name.name.as_str()).collect(),
            ExprKind::Lambda(l) => l.params.iter().map(|p| p.name.name.as_str()).collect(),
            _ => Vec::new(),
        };
        if let Some(p) = params.iter().find(|p| self.names.iter().any(|n| n == *p)) {
            self.bad.get_or_insert((
                format!("a function in the body has a parameter `{p}`"),
                e.span,
            ));
        }
        let fun = matches!(e.kind, ExprKind::Function(_) | ExprKind::Lambda(_));
        if fun {
            self.depth += 1;
        }
        walk_expr(self, e);
        if fun {
            self.depth -= 1;
        }
    }
}

struct Subst<'a> {
    name: &'a str,
    value: &'a Expr,
    key: Option<&'a str>,
    index: Expr,
}

impl VisitMut for Subst<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &e.kind {
            let by = if n == self.name {
                Some(self.value)
            } else if Some(n.as_str()) == self.key {
                Some(&self.index)
            } else {
                None
            };
            if let Some(by) = by {
                *e = Expr {
                    kind: by.kind.clone(),
                    span: e.span,
                };
            }
            return;
        }
        walk_expr(self, e);
    }
}
