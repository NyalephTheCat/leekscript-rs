//! Build variants: `@define` constants, `@cfg` declarations, and the folding that removes
//! the code they disable.
//!
//! * `@define global NAME = literal` declares a compile-time constant: the declaration is
//!   removed and every read of `NAME` becomes the literal. A build overrides the value
//!   ([`crate::CompileOptions::defines`]). Assigning it is an error. The value may also be an
//!   unrolled range `unroll(a, b)` of literals, named for its loops: `for (var i in WORDS)`.
//! * `@cfg("feature")` before a declaration (function, class, global, variable) keeps it only
//!   when the build enables `feature` ([`crate::CompileOptions::features`]).
//! * Debug-only code, kept when the build enables the feature [`DEBUG`]: `@debug` before a
//!   declaration is `@cfg("debug")`, and a statement calling a removed `@debug` function goes
//!   with it (other uses are an error). A statement `assert(c)` / `assert(c, message)` (v5's
//!   test assert) becomes `if (!(c)) debugE("Assertion failed: …")` (the message, or the
//!   condition's text) in debug builds, in both versions; other builds remove it, its
//!   arguments not evaluated. An `assert` in an expression stays v5's function.
//! * Folding: `!`, `&&`, `||`, `==`, `!=` on boolean, integer and string literals, `<`, `<=`,
//!   `>`, `>=` on integers, ternaries
//!   and `if`/`else` on a literal condition are reduced, so `if (DEBUG) log(…)` disappears
//!   from a build where `DEBUG` is `false`. Optimised builds also fold arithmetic on literals
//!   ([`fold_value`]).
//!
//! A local variable or parameter named like a `@define` constant would be replaced too:
//! constants are meant to be named in capitals, apart from local names.

use std::collections::{HashMap, HashSet};

use leekscript_syntax::ast::*;
use leekscript_syntax::span::Span;
use leekscript_syntax::{ParseOptions, Version, parse};

use crate::compile::{CompileOptions, Error};

/// `unroll(a, b)` with literal bounds ([`crate::unroll`]).
fn is_unroll(e: &Expr) -> bool {
    matches!(&e.kind, ExprKind::Call { callee, args }
        if matches!(&callee.kind, ExprKind::Ident(n) if n == "unroll")
            && (1..=2).contains(&args.len())
            && args.iter().all(is_literal))
}
use crate::visit::{VisitMut, walk_block, walk_body, walk_expr, walk_program, walk_stmt};

/// Runs the pass on `program`.
/// A `@define` constant, for an editor: its declaration and the reads it replaced.
#[derive(Debug, Clone, PartialEq)]
pub struct Defined {
    /// Its name (in the bundle).
    pub name: String,
    /// Span of the declared name.
    pub decl: Span,
    /// Span of the value written in the source.
    pub value: Span,
    /// The value the build uses, when an option overrides the source's (`-D NAME=…`).
    pub overridden: Option<String>,
    /// Spans of the reads (replaced by the value).
    pub uses: Vec<Span>,
}

/// Runs the pass; the `@define` constants go to `defined`.
pub fn run(
    program: &mut Program,
    options: &CompileOptions,
    defined: &mut Vec<Defined>,
) -> Vec<Error> {
    let mut errors = Vec::new();
    // `@cfg`.
    for s in &program.statements {
        if let StmtKind::Function(f) = &s.kind
            && f.name.name == ASSERT
        {
            errors.push(Error::new(
                format!("`{ASSERT}` is reserved (v5's assert, debug-build checks in lsx)"),
                f.name.span,
            ));
        }
    }
    let mut cfg = Cfg {
        features: &options.features,
        debug: options.features.iter().any(|f| f == DEBUG),
        removed: HashSet::new(),
        errors: &mut errors,
    };
    cfg.filter(&mut program.statements);
    walk_program(&mut cfg, program);
    program
        .statements
        .retain(|s| !matches!(s.kind, StmtKind::Empty));
    // `@define`.
    let mut values: HashMap<String, Expr> = HashMap::new();
    program.statements.retain(|s| {
        let StmtKind::Global(g) = &s.kind else {
            return true;
        };
        if !g.annotations.iter().any(|a| a.name.name == "define") {
            return true;
        }
        for item in &g.items {
            defined.push(Defined {
                name: item.name.name.clone(),
                decl: item.name.span,
                value: item.init.as_ref().map_or(item.span, |e| e.span),
                overridden: options.defines.get(&item.name.name).cloned(),
                uses: Vec::new(),
            });
            let value = match options.defines.get(&item.name.name) {
                Some(text) => match literal(text) {
                    Some(e) => e,
                    None => {
                        errors.push(Error::new(
                            format!("--define {}={text}: not a literal", item.name.name),
                            item.span,
                        ));
                        continue;
                    }
                },
                None => match &item.init {
                    Some(e) if is_literal(e) || is_unroll(e) => e.clone(),
                    _ => {
                        errors.push(Error::new(
                            format!("@define {}: the value must be a literal", item.name.name),
                            item.span,
                        ));
                        continue;
                    }
                },
            };
            values.insert(item.name.name.clone(), value);
        }
        false
    });
    let mut sub = Substitute {
        values: &values,
        errors: &mut errors,
        defined,
    };
    walk_program(&mut sub, program);
    walk_program(
        &mut Fold {
            arith: options.optimize,
            folded: 0,
        },
        program,
    );
    fold_statements(&mut program.statements);
    errors
}

/// Parses a literal given on the command line.
pub(crate) fn literal(text: &str) -> Option<Expr> {
    let parsed = parse(&format!("return {text}"), &ParseOptions::new(Version::V4));
    if !parsed.is_ok() {
        return None;
    }
    match parsed.program.statements.into_iter().next()?.kind {
        StmtKind::Return(ReturnStmt {
            value: Some(e),
            optional: false,
        }) if is_literal(&e) => Some(e),
        _ => None,
    }
}

fn is_literal(e: &Expr) -> bool {
    matches!(
        e.kind,
        ExprKind::Number(_) | ExprKind::String(_) | ExprKind::Bool(_) | ExprKind::Null
    )
}

// -- @cfg ---------------------------------------------------------------------------------------

/// The feature of debug builds.
pub const DEBUG: &str = "debug";

/// The checks of debug builds.
pub const ASSERT: &str = "assert";

struct Cfg<'a> {
    features: &'a [String],
    /// The build enables [`DEBUG`].
    debug: bool,
    /// `@debug` functions removed from this build.
    removed: HashSet<String>,
    errors: &'a mut Vec<Error>,
}

impl Cfg<'_> {
    /// Whether the annotations keep their declaration.
    fn keeps(&mut self, annotations: &[Annotation]) -> bool {
        let mut keep = true;
        for a in annotations.iter().filter(|a| a.name.name == "debug") {
            if !a.args.is_empty() {
                self.errors
                    .push(Error::new("@debug takes no argument", a.span));
            }
            keep &= self.debug;
        }
        for a in annotations.iter().filter(|a| a.name.name == "cfg") {
            match a.args.as_slice() {
                [AnnotationArg { name: None, value }] => match &value.kind {
                    ExprKind::String(s) => keep &= self.features.contains(&s.value),
                    _ => self
                        .errors
                        .push(Error::new("@cfg takes a feature name (a string)", a.span)),
                },
                _ => self
                    .errors
                    .push(Error::new("@cfg takes one feature name", a.span)),
            }
        }
        keep
    }

    fn filter(&mut self, stmts: &mut Vec<Stmt>) {
        stmts.retain(|s| match &s.kind {
            StmtKind::Function(f) => {
                let keep = self.keeps(&f.annotations);
                if !keep {
                    self.removed.insert(f.name.name.clone());
                }
                keep
            }
            StmtKind::Class(c) => self.keeps(&c.annotations),
            StmtKind::Global(g) => self.keeps(&g.annotations),
            StmtKind::Var(v) => self.keeps(&v.annotations),
            _ => true,
        });
    }
}

impl Cfg<'_> {
    /// `assert(c[, message])` as its debug-build check.
    fn check(&mut self, args: &[Expr], span: Span) -> Option<StmtKind> {
        let (cond, message) = match args {
            [c] => (c, None),
            [c, m] => (c, Some(m)),
            _ => {
                self.errors.push(Error::new(
                    "assert takes a condition and an optional message",
                    span,
                ));
                return None;
            }
        };
        let text = crate::print::print_expr(
            cond,
            &crate::print::PrintOptions {
                version: Version::V5,
            },
        )
        .unwrap_or_default();
        let text = match message {
            Some(m) => Expr {
                kind: ExprKind::Binary {
                    op: BinaryOp::Add,
                    op_span: span,
                    left: Box::new(crate::comptime::string("Assertion failed: ", span).ok()?),
                    right: Box::new(m.clone()),
                },
                span,
            },
            None => crate::comptime::string(&format!("Assertion failed: {text}"), span)
                .or_else(|_| crate::comptime::string("Assertion failed", span))
                .ok()?,
        };
        let ident = |n: &str| Expr {
            kind: ExprKind::Ident(n.into()),
            span,
        };
        Some(StmtKind::If(IfStmt {
            cond: Expr {
                kind: ExprKind::Unary {
                    op: UnaryOp::Not,
                    op_span: span,
                    operand: Box::new(Expr {
                        kind: ExprKind::Paren(Box::new(cond.clone())),
                        span: cond.span,
                    }),
                },
                span,
            },
            then_body: Body::Single(Box::new(Stmt {
                kind: StmtKind::Expr(Expr {
                    kind: ExprKind::Call {
                        callee: Box::new(ident("debugE")),
                        args: vec![text],
                    },
                    span,
                }),
                span,
            })),
            else_branch: None,
        }))
    }
}

impl VisitMut for Cfg<'_> {
    fn visit_block(&mut self, b: &mut Block) {
        self.filter(&mut b.statements);
        walk_block(self, b);
        b.statements.retain(|s| !matches!(s.kind, StmtKind::Empty));
    }

    fn visit_body(&mut self, b: &mut Body) {
        walk_body(self, b);
        if let Body::Single(s) = b
            && matches!(s.kind, StmtKind::Empty)
        {
            *b = Body::Block(Block {
                statements: Vec::new(),
                span: s.span,
            });
        }
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &e.kind
            && self.removed.contains(n)
        {
            self.errors.push(Error::new(
                format!("`{n}` is debug-only: call it as a statement"),
                e.span,
            ));
        }
        walk_expr(self, e);
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Expr(Expr {
            kind: ExprKind::Call { callee, args },
            span,
        }) = &s.kind
            && let ExprKind::Ident(f) = &callee.kind
        {
            if self.removed.contains(f) || (f == ASSERT && !self.debug) {
                s.kind = StmtKind::Empty;
                return;
            }
            if f == ASSERT {
                let (args, span) = (args.clone(), *span);
                if let Some(k) = self.check(&args, span) {
                    s.kind = k;
                }
                walk_stmt(self, s);
                return;
            }
        }
        if let StmtKind::Class(c) = &mut s.kind {
            let mut members = std::mem::take(&mut c.members);
            members.retain(|m| self.keeps(&m.annotations));
            c.members = members;
        }
        walk_stmt(self, s);
    }
}

// -- @define substitution ------------------------------------------------------------------------

struct Substitute<'a> {
    values: &'a HashMap<String, Expr>,
    errors: &'a mut Vec<Error>,
    defined: &'a mut Vec<Defined>,
}

impl VisitMut for Substitute<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        match &e.kind {
            ExprKind::Binary { op, left, .. } if op.is_assignment() => {
                if let ExprKind::Ident(n) = &left.kind
                    && self.values.contains_key(n)
                {
                    self.errors.push(Error::new(
                        format!("@define {n} cannot be assigned"),
                        e.span,
                    ));
                    return;
                }
            }
            ExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec,
                operand,
                ..
            }
            | ExprKind::Postfix {
                op: PostfixOp::Inc | PostfixOp::Dec,
                operand,
                ..
            } => {
                if let ExprKind::Ident(n) = &operand.kind
                    && self.values.contains_key(n)
                {
                    self.errors.push(Error::new(
                        format!("@define {n} cannot be assigned"),
                        e.span,
                    ));
                    return;
                }
            }
            ExprKind::Ident(n) => {
                if let Some(v) = self.values.get(n) {
                    if let Some(d) = self.defined.iter_mut().find(|d| &d.name == n) {
                        d.uses.push(e.span);
                    }
                    *e = Expr {
                        kind: v.kind.clone(),
                        span: e.span,
                    };
                }
                return;
            }
            _ => {}
        }
        walk_expr(self, e);
    }
}

// -- folding --------------------------------------------------------------------------------------

/// A literal's value, for folding.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Lit {
    Bool(bool),
    Int(i64),
    Str(String),
    Null,
}

pub(crate) fn lit(e: &Expr) -> Option<Lit> {
    match &e.kind {
        ExprKind::Bool(b) => Some(Lit::Bool(*b)),
        ExprKind::Null => Some(Lit::Null),
        ExprKind::String(s) => Some(Lit::Str(s.value.clone())),
        ExprKind::Number(NumberLit {
            value: NumberValue::Integer(i),
            ..
        }) => Some(Lit::Int(*i)),
        ExprKind::Paren(x) => lit(x),
        _ => None,
    }
}

/// Truthiness of a literal (semantics spec: zero, empty string, null and false are false).
fn truthy(l: &Lit) -> bool {
    match l {
        Lit::Bool(b) => *b,
        Lit::Int(i) => *i != 0,
        Lit::Str(s) => !s.is_empty(),
        Lit::Null => false,
    }
}

fn bool_expr(b: bool, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Bool(b),
        span,
    }
}

/// Folds literal conditions (and literal arithmetic when `arith`).
pub(crate) struct Fold {
    pub arith: bool,
    /// Expressions folded so far.
    pub folded: usize,
}

/// Folds literal conditions and arithmetic in `b` (see the module documentation).
pub(crate) fn fold_block(b: &mut Block) {
    Fold {
        arith: true,
        folded: 0,
    }
    .visit_block(b);
}

/// A literal operand of an arithmetic fold.
#[derive(Debug, Clone, PartialEq)]
enum Num {
    Int(i64),
    Real(f64),
    Str(String),
}

fn num(e: &Expr) -> Option<Num> {
    match &e.kind {
        ExprKind::Number(NumberLit { value, .. }) => match value {
            NumberValue::Integer(i) => Some(Num::Int(*i)),
            NumberValue::Real(r) => Some(Num::Real(*r)),
            NumberValue::BigInteger(_) => None,
        },
        ExprKind::String(s) => Some(Num::Str(s.value.clone())),
        ExprKind::Paren(x) => num(x),
        _ => None,
    }
}

fn real_of(n: &Num) -> Option<f64> {
    match n {
        Num::Int(i) => Some(*i as f64),
        Num::Real(r) => Some(*r),
        Num::Str(_) => None,
    }
}

/// The literal for a folded value (`None` when it has no exact literal: `i64::MIN`, a
/// non-finite real, a string that cannot be quoted).
fn num_expr(n: Num, span: Span) -> Option<Expr> {
    match n {
        Num::Int(i) if i != i64::MIN => Some(crate::comptime::number(
            i.unsigned_abs().to_string(),
            i < 0,
            NumberValue::Integer(i),
            span,
        )),
        Num::Real(r) if r.is_finite() => {
            let mut raw = format!("{}", r.abs());
            if !raw.contains('.') {
                raw.push_str(".0");
            }
            Some(crate::comptime::number(
                raw,
                r.is_sign_negative(),
                NumberValue::Real(r),
                span,
            ))
        }
        Num::Str(s) => crate::comptime::string(&s, span).ok(),
        _ => None,
    }
}

/// `e` computed at build time when it is arithmetic on literals: integer `+ - * \ %` (wrapping
/// like the VM, no division by zero), bit operations and shifts, real `+ - * /` (finite
/// results), unary `-` and `~`, and string concatenation with strings and integers. Booleans,
/// `null`, big integers and `**` stay (their conversions differ between versions).
pub(crate) fn fold_value(e: &Expr) -> Option<Expr> {
    let span = e.span;
    // `[x, y, …][k]`, the items literals (or arrays of them) and `k` an index in range: the item.
    if let ExprKind::Index { target, index, .. } = &e.kind {
        let mut t = target.as_ref();
        while let ExprKind::Paren(x) = &t.kind {
            t = x;
        }
        let ExprKind::Array(items) = &t.kind else {
            return None;
        };
        let Num::Int(k) = num(index)? else {
            return None;
        };
        fn plain(e: &Expr) -> bool {
            match &e.kind {
                ExprKind::Array(xs) => xs.iter().all(plain),
                ExprKind::Paren(x) => plain(x),
                _ => num(e).is_some() || matches!(e.kind, ExprKind::Bool(_) | ExprKind::Null),
            }
        }
        if !items.iter().all(plain) {
            return None;
        }
        return usize::try_from(k).ok().and_then(|k| items.get(k)).cloned();
    }
    let v = match &e.kind {
        ExprKind::Unary { op, operand, .. } => match (op, num(operand)?) {
            (UnaryOp::Neg, Num::Int(i)) => Num::Int(i.checked_neg()?),
            (UnaryOp::Neg, Num::Real(r)) => Num::Real(-r),
            (UnaryOp::BitNot, Num::Int(i)) => Num::Int(!i),
            _ => return None,
        },
        ExprKind::Binary {
            op, left, right, ..
        } => {
            let (a, b) = (num(left)?, num(right)?);
            match (op, &a, &b) {
                (BinaryOp::Add, Num::Str(x), Num::Str(y)) => Num::Str(format!("{x}{y}")),
                (BinaryOp::Add, Num::Str(x), Num::Int(y)) => Num::Str(format!("{x}{y}")),
                (BinaryOp::Add, Num::Int(x), Num::Str(y)) => Num::Str(format!("{x}{y}")),
                (_, Num::Str(_), _) | (_, _, Num::Str(_)) => return None,
                (op, Num::Int(x), Num::Int(y)) => {
                    let (x, y) = (*x, *y);
                    let s = (y & 63) as u32;
                    Num::Int(match op {
                        BinaryOp::Add => x.wrapping_add(y),
                        BinaryOp::Sub => x.wrapping_sub(y),
                        BinaryOp::Mul => x.wrapping_mul(y),
                        BinaryOp::IntDiv if y != 0 => x.wrapping_div(y),
                        BinaryOp::Mod if y != 0 => x.wrapping_rem(y),
                        BinaryOp::BitAnd => x & y,
                        BinaryOp::BitOr => x | y,
                        BinaryOp::BitXor => x ^ y,
                        BinaryOp::Shl => x.wrapping_shl(s),
                        BinaryOp::Shr => x.wrapping_shr(s),
                        BinaryOp::UShr => ((x as u64) >> s) as i64,
                        BinaryOp::Div if y != 0 => {
                            return num_expr(Num::Real(x as f64 / y as f64), span);
                        }
                        _ => return None,
                    })
                }
                (op, a, b) => {
                    let (x, y) = (real_of(a)?, real_of(b)?);
                    Num::Real(match op {
                        BinaryOp::Add => x + y,
                        BinaryOp::Sub => x - y,
                        BinaryOp::Mul => x * y,
                        BinaryOp::Div => x / y,
                        _ => return None,
                    })
                }
            }
        }
        _ => return None,
    };
    num_expr(v, span)
}

impl VisitMut for Fold {
    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        let span = e.span;
        if self.arith
            && let Some(f) = fold_value(e)
        {
            *e = f;
            self.folded += 1;
            return;
        }
        let folded = match &mut e.kind {
            ExprKind::Unary {
                op: UnaryOp::Not | UnaryOp::NotKeyword,
                operand,
                ..
            } => lit(operand).map(|l| bool_expr(!truthy(&l), span)),
            ExprKind::Binary {
                op: BinaryOp::And,
                left,
                right,
                ..
            } => match lit(left) {
                // `false && x` is false; `true && x` is x converted to a boolean, which only
                // a literal x can give here.
                Some(l) if !truthy(&l) => Some(bool_expr(false, span)),
                Some(_) => lit(right).map(|r| bool_expr(truthy(&r), span)),
                None => None,
            },
            ExprKind::Binary {
                op: BinaryOp::Or,
                left,
                right,
                ..
            } => match lit(left) {
                Some(l) if truthy(&l) => Some(bool_expr(true, span)),
                Some(_) => lit(right).map(|r| bool_expr(truthy(&r), span)),
                None => None,
            },
            ExprKind::Binary {
                op: op @ (BinaryOp::Eq | BinaryOp::Ne | BinaryOp::StrictEq | BinaryOp::StrictNe),
                left,
                right,
                ..
            } => match (lit(left), lit(right)) {
                // Same-kind literals only: mixed kinds follow the version's equality rules.
                (Some(a), Some(b)) if std::mem::discriminant(&a) == std::mem::discriminant(&b) => {
                    let eq = a == b;
                    Some(bool_expr(
                        if matches!(op, BinaryOp::Eq | BinaryOp::StrictEq) {
                            eq
                        } else {
                            !eq
                        },
                        span,
                    ))
                }
                _ => None,
            },
            ExprKind::Binary {
                op: op @ (BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge),
                left,
                right,
                ..
            } => match (lit(left), lit(right)) {
                (Some(Lit::Int(a)), Some(Lit::Int(b))) => Some(bool_expr(
                    match op {
                        BinaryOp::Lt => a < b,
                        BinaryOp::Le => a <= b,
                        BinaryOp::Gt => a > b,
                        _ => a >= b,
                    },
                    span,
                )),
                _ => None,
            },
            ExprKind::Ternary {
                cond,
                then,
                otherwise,
            } => lit(cond).map(|c| {
                if truthy(&c) {
                    std::mem::replace(then.as_mut(), bool_expr(false, span))
                } else {
                    std::mem::replace(otherwise.as_mut(), bool_expr(false, span))
                }
            }),
            _ => None,
        };
        if let Some(f) = folded {
            *e = f;
            self.folded += 1;
        }
    }

    fn visit_block(&mut self, b: &mut Block) {
        walk_block(self, b);
        fold_statements(&mut b.statements);
    }

    fn visit_body(&mut self, b: &mut Body) {
        walk_body(self, b);
        if let Body::Block(block) = b {
            fold_statements(&mut block.statements);
        }
    }
}

/// Replaces each `if` on a literal condition by the branch it takes (spliced into the list
/// when braced; scoping is kept by the target's block rules: v4 and v5 both scope a braced
/// body, so a taken branch declaring variables stays an `if (true)` block).
pub(crate) fn fold_statements(stmts: &mut Vec<Stmt>) {
    let mut out: Vec<Stmt> = Vec::with_capacity(stmts.len());
    for s in stmts.drain(..) {
        // A spliced branch ending the block: what follows is unreachable (and refused after
        // `return`, `break` or `continue`), except the declarations (hoisted: functions,
        // classes, enums — the lsx prelude's follow the root's code).
        if out.iter().any(|l| {
            matches!(
                l.kind,
                StmtKind::Return(ReturnStmt {
                    optional: false,
                    ..
                }) | StmtKind::Break
                    | StmtKind::Continue
            )
        }) {
            if matches!(s.kind, StmtKind::Function(_) | StmtKind::Class(_)) {
                out.push(s);
            }
            continue;
        }
        match s.kind {
            StmtKind::If(i) => match lit(&i.cond) {
                Some(c) => {
                    let taken = if truthy(&c) {
                        Some(i.then_body)
                    } else {
                        i.else_branch.map(|e| match e.kind {
                            ElseKind::If(next) => Body::Single(Box::new(Stmt {
                                kind: StmtKind::If(next),
                                span: e.span,
                            })),
                            ElseKind::Else(b) => b,
                        })
                    };
                    match taken {
                        None | Some(Body::Empty(_)) => {}
                        Some(Body::Single(st)) => {
                            let mut one = vec![*st];
                            fold_statements(&mut one);
                            out.extend(one);
                        }
                        Some(Body::Block(block)) => {
                            if declares(&block.statements) {
                                // Keep the scope: `if (true) { … }` costs nothing (constant
                                // conditions are folded by the reference compiler too).
                                out.push(Stmt {
                                    kind: StmtKind::If(IfStmt {
                                        cond: bool_expr(true, i.cond.span),
                                        then_body: Body::Block(block),
                                        else_branch: None,
                                    }),
                                    span: s.span,
                                });
                            } else {
                                out.extend(block.statements);
                            }
                        }
                    }
                }
                None => out.push(Stmt {
                    kind: StmtKind::If(i),
                    span: s.span,
                }),
            },
            kind => out.push(Stmt { kind, span: s.span }),
        }
    }
    *stmts = out;
}

fn declares(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|s| {
        matches!(
            s.kind,
            StmtKind::Var(_) | StmtKind::Function(_) | StmtKind::Class(_)
        )
    })
}
