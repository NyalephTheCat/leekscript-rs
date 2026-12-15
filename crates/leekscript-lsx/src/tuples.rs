//! Tuple returns: a function returning `[x, y, …]` to destructuring calls only returns `x` and
//! leaves the others in globals.
//!
//! `var [a, b] = f()` builds an array in `f` and reads it twice; with `f` ending
//! `__lsxR1 = y; return x;` the call site is `var a = f(), b = __lsxR1`: 11 operations per call
//! against 17 (measured on a 2-tuple). The globals are shared by every such function: a call
//! site reads them right after the call returns.
//!
//! Conditions: a top-level function, named only as the callee of destructurings
//! ([`DESTRUCTURE`] temporaries, made by the parser for `var [a, b] = f(…)` and
//! `[a, b] = f(…)`, read only at literal indexes); its body ends with a `return`, and every
//! `return` of it (not of its lambdas) returns an array literal of the same length, longer than
//! every index read. Elements with effects (calls, assignments) keep their order: the first goes
//! to a local first.

use std::collections::{HashMap, HashSet};

use leekscript_syntax::ast::*;
use leekscript_syntax::span::Span;

use crate::visit::*;

/// Prefix of the parser's destructuring temporaries.
pub const DESTRUCTURE: &str = "__lsxD";

/// Prefix of the result globals.
pub const RESULT: &str = "__lsxR";

/// Rewrites the tuple-returning functions of `program`; returns how many.
pub fn run(program: &mut Program) -> usize {
    // Functions and their returns' lengths.
    let mut lengths: HashMap<String, usize> = HashMap::new();
    for s in &program.statements {
        if let StmtKind::Function(f) = &s.kind
            && let Some(n) = tuple_length(&f.body)
        {
            lengths.insert(f.name.name.clone(), n);
        }
    }
    if lengths.is_empty() {
        return 0;
    }
    let mut c = Census::default();
    walk_program(&mut c, program);
    let names: HashSet<String> = lengths
        .iter()
        .filter(|(f, n)| {
            let uses = c.idents.get(*f).copied().unwrap_or(0);
            let calls = c.calls.get(*f);
            calls.is_some_and(|k| k.count == uses && k.max_index < **n)
        })
        .map(|(f, _)| f.clone())
        .collect();
    if names.is_empty() {
        return 0;
    }
    let width = names.iter().map(|f| lengths[f]).max().unwrap_or(0);
    let mut temps: HashSet<String> = HashSet::new();
    for s in &mut program.statements {
        if let StmtKind::Function(f) = &mut s.kind
            && names.contains(&f.name.name)
        {
            let mut r = Returns;
            r.visit_block(&mut f.body);
        }
    }
    let mut sites = Sites {
        functions: &names,
        temps: &mut temps,
    };
    walk_program(&mut sites, program);
    let mut index = Index { temps: &temps };
    walk_program(&mut index, program);
    let span = Span::default();
    program.statements.insert(
        0,
        Stmt {
            kind: StmtKind::Global(GlobalDecl {
                annotations: Vec::new(),
                ty: None,
                items: (1..width)
                    .map(|k| VarItem {
                        name: Ident {
                            name: format!("{RESULT}{k}"),
                            span,
                        },
                        init: None,
                        span,
                    })
                    .collect(),
            }),
            span,
        },
    );
    names.len()
}

/// The length shared by every `return` of a body ending with one, if they all return array
/// literals.
fn tuple_length(body: &Block) -> Option<usize> {
    if !matches!(
        body.statements.last().map(|s| &s.kind),
        Some(StmtKind::Return(_))
    ) {
        return None;
    }
    let mut f = FindReturns {
        lengths: Vec::new(),
        other: false,
    };
    f.visit_block(&mut body.clone());
    let n = *f.lengths.first()?;
    (!f.other && n >= 2 && f.lengths.iter().all(|&k| k == n)).then_some(n)
}

struct FindReturns {
    lengths: Vec<usize>,
    other: bool,
}

impl VisitMut for FindReturns {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Return(r) = &s.kind {
            match &r.value {
                Some(Expr {
                    kind: ExprKind::Array(items),
                    ..
                }) if !r.optional => self.lengths.push(items.len()),
                _ => self.other = true,
            }
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        // Lambdas and function expressions return for themselves.
        if !matches!(e.kind, ExprKind::Function(_) | ExprKind::Lambda(_)) {
            walk_expr(self, e);
        }
    }
}

#[derive(Default)]
struct Calls {
    count: usize,
    max_index: usize,
}

#[derive(Default)]
struct Census {
    idents: HashMap<String, usize>,
    /// Destructuring calls by function: how many, the largest index read.
    calls: HashMap<String, Calls>,
    /// Indexes read of each destructuring temporary.
    reads: HashMap<String, usize>,
    /// Temporary → function it holds the result of.
    holds: HashMap<String, String>,
}

impl VisitMut for Census {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Var(d) = &s.kind {
            for i in &d.items {
                if i.name.name.starts_with(DESTRUCTURE)
                    && let Some(Expr {
                        kind: ExprKind::Call { callee, .. },
                        ..
                    }) = &i.init
                    && let ExprKind::Ident(f) = &callee.kind
                {
                    self.holds.insert(i.name.name.clone(), f.clone());
                    self.calls.entry(f.clone()).or_default().count += 1;
                }
            }
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        match &e.kind {
            ExprKind::Ident(n) => *self.idents.entry(n.clone()).or_default() += 1,
            ExprKind::Index { target, index, .. } => {
                if let ExprKind::Ident(t) = &target.kind
                    && let Some(f) = self.holds.get(t)
                {
                    let i = match index.kind {
                        ExprKind::Number(NumberLit {
                            value: NumberValue::Integer(i),
                            ..
                        }) if i >= 0 => i as usize,
                        _ => usize::MAX,
                    };
                    let c = self.calls.entry(f.clone()).or_default();
                    c.max_index = c.max_index.max(i);
                    *self.reads.entry(t.clone()).or_default() += 1;
                }
            }
            _ => {}
        }
        walk_expr(self, e);
    }
}

/// Whether evaluating `e` can change anything (calls, assignments, increments).
fn effects(e: &Expr) -> bool {
    struct Find(bool);
    impl VisitMut for Find {
        fn visit_expr(&mut self, e: &mut Expr) {
            match &e.kind {
                ExprKind::Call { .. } | ExprKind::Postfix { .. } => self.0 = true,
                ExprKind::Binary { op, .. } if op.is_assignment() => self.0 = true,
                ExprKind::Unary {
                    op: UnaryOp::PreInc | UnaryOp::PreDec,
                    ..
                } => self.0 = true,
                ExprKind::Function(_) | ExprKind::Lambda(_) => return,
                _ => {}
            }
            walk_expr(self, e);
        }
    }
    let mut f = Find(false);
    f.visit_expr(&mut e.clone());
    f.0
}

fn ident(name: &str, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Ident(name.to_string()),
        span,
    }
}

fn assign(name: &str, value: Expr, span: Span) -> Stmt {
    Stmt {
        kind: StmtKind::Expr(Expr {
            kind: ExprKind::Binary {
                op: BinaryOp::Assign,
                op_span: span,
                left: Box::new(ident(name, span)),
                right: Box::new(value),
            },
            span,
        }),
        span,
    }
}

/// `return [x, y, z]` → `__lsxR1 = y; __lsxR2 = z; return x;` (x first to a local when an
/// element has effects).
struct Returns;

impl Returns {
    fn rewrite(items: Vec<Expr>, span: Span) -> Vec<Stmt> {
        let ordered = items.iter().any(effects);
        let mut items = items.into_iter();
        let first = items.next().expect("two elements or more");
        let mut out = Vec::new();
        let first = if ordered {
            let local = format!("{RESULT}0");
            out.push(Stmt {
                kind: StmtKind::Var(VarDecl {
                    annotations: Vec::new(),
                    kind: DeclKind::Var(span),
                    items: vec![VarItem {
                        name: Ident {
                            name: local.clone(),
                            span,
                        },
                        init: Some(first),
                        span,
                    }],
                }),
                span,
            });
            ident(&local, span)
        } else {
            first
        };
        for (k, v) in items.enumerate() {
            out.push(assign(&format!("{RESULT}{}", k + 1), v, span));
        }
        out.push(Stmt {
            kind: StmtKind::Return(ReturnStmt {
                optional: false,
                value: Some(first),
            }),
            span,
        });
        out
    }

    fn list(stmts: &mut Vec<Stmt>) {
        let mut out = Vec::with_capacity(stmts.len());
        for s in stmts.drain(..) {
            match s.kind {
                StmtKind::Return(ReturnStmt {
                    value:
                        Some(Expr {
                            kind: ExprKind::Array(items),
                            ..
                        }),
                    ..
                }) => {
                    let rewritten = Self::rewrite(items, s.span);
                    // A local needs its own scope when the return is not last in a block.
                    out.extend(rewritten);
                }
                kind => out.push(Stmt { kind, span: s.span }),
            }
        }
        *stmts = out;
    }
}

impl VisitMut for Returns {
    fn visit_block(&mut self, b: &mut Block) {
        walk_block(self, b);
        Self::list(&mut b.statements);
    }

    fn visit_body(&mut self, b: &mut Body) {
        walk_body(self, b);
        if let Body::Single(s) = b
            && matches!(s.kind, StmtKind::Return(_))
        {
            let span = s.span;
            let mut list = vec![std::mem::replace(
                s.as_mut(),
                Stmt {
                    kind: StmtKind::Empty,
                    span,
                },
            )];
            Self::list(&mut list);
            let span = list[0].span;
            *b = Body::Block(Block {
                statements: list,
                span,
            });
        }
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if !matches!(e.kind, ExprKind::Function(_) | ExprKind::Lambda(_)) {
            walk_expr(self, e);
        }
    }
}

/// Finds the destructuring temporaries holding calls of the rewritten functions.
struct Sites<'a> {
    functions: &'a HashSet<String>,
    temps: &'a mut HashSet<String>,
}

impl VisitMut for Sites<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Var(d) = &s.kind {
            for i in &d.items {
                if i.name.name.starts_with(DESTRUCTURE)
                    && let Some(Expr {
                        kind: ExprKind::Call { callee, .. },
                        ..
                    }) = &i.init
                    && let ExprKind::Ident(f) = &callee.kind
                    && self.functions.contains(f)
                {
                    self.temps.insert(i.name.name.clone());
                }
            }
        }
        walk_stmt(self, s);
    }
}

/// `t[0]` → `t` (the call's result), `t[k]` → `__lsxR<k>`.
struct Index<'a> {
    temps: &'a HashSet<String>,
}

/// `t[0]` of a temporary in `e`, if `e` is just that.
fn first_of<'e>(e: &'e Expr, temps: &HashSet<String>) -> Option<&'e str> {
    match &e.kind {
        ExprKind::Index { target, index, .. } => match (&target.kind, &index.kind) {
            (
                ExprKind::Ident(t),
                ExprKind::Number(NumberLit {
                    value: NumberValue::Integer(0),
                    ..
                }),
            ) if temps.contains(t) => Some(t),
            _ => None,
        },
        _ => None,
    }
}

impl VisitMut for Index<'_> {
    /// `var t = f(), a = t[0], …` → `var a = f(), …`.
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Var(d) = &mut s.kind {
            let mut k = 0;
            while k + 1 < d.items.len() {
                let merge = self.temps.contains(&d.items[k].name.name)
                    && d.items[k + 1]
                        .init
                        .as_ref()
                        .and_then(|e| first_of(e, self.temps))
                        == Some(d.items[k].name.name.as_str());
                if merge {
                    let next = d.items.remove(k + 1);
                    d.items[k].name = next.name;
                }
                k += 1;
            }
        }
        walk_stmt(self, s);
    }

    /// `var t = f(); a = t[0];` → `a = f();`.
    fn visit_block(&mut self, b: &mut Block) {
        let mut k = 0;
        while k + 1 < b.statements.len() {
            let temp = match &b.statements[k].kind {
                StmtKind::Var(d)
                    if d.items.len() == 1 && self.temps.contains(&d.items[0].name.name) =>
                {
                    Some(d.items[0].name.name.clone())
                }
                _ => None,
            };
            let target = temp.as_ref().and_then(|t| match &b.statements[k + 1].kind {
                StmtKind::Expr(Expr {
                    kind:
                        ExprKind::Binary {
                            op: BinaryOp::Assign,
                            left,
                            right,
                            ..
                        },
                    ..
                }) if matches!(left.kind, ExprKind::Ident(_))
                    && first_of(right, self.temps) == Some(t.as_str()) =>
                {
                    Some((**left).clone())
                }
                _ => None,
            });
            if let Some(left) = target {
                b.statements.remove(k + 1);
                let StmtKind::Var(d) = &mut b.statements[k].kind else {
                    unreachable!()
                };
                let call = d.items[0].init.take().expect("a call");
                let span = b.statements[k].span;
                b.statements[k].kind = StmtKind::Expr(Expr {
                    kind: ExprKind::Binary {
                        op: BinaryOp::Assign,
                        op_span: span,
                        left: Box::new(left),
                        right: Box::new(call),
                    },
                    span,
                });
            }
            k += 1;
        }
        walk_block(self, b);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Index { target, index, .. } = &e.kind
            && let ExprKind::Ident(t) = &target.kind
            && self.temps.contains(t)
            && let ExprKind::Number(NumberLit {
                value: NumberValue::Integer(k),
                ..
            }) = index.kind
        {
            let name = if k == 0 {
                t.clone()
            } else {
                format!("{RESULT}{k}")
            };
            *e = ident(&name, e.span);
            return;
        }
        walk_expr(self, e);
    }
}
