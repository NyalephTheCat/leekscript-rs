//! Compile-time evaluation: `@comptime` functions and globals.
//!
//! * `@comptime function f(…)` exists at build time only: it is removed from the outputs.
//! * `@comptime global NAME = expr` is evaluated at build time, in leekscript-vm (version 5,
//!   without host functions, an operation budget of [`BUDGET`]); `expr` may call the program's
//!   functions (`@comptime` or not) and use earlier `@comptime` globals. The result replaces
//!   every read of `NAME`:
//!   - a number, boolean, string or `null` as that literal;
//!   - an array, map, set or object as a `static final` field of the generated class
//!     [`CLASS`] (`Lsx.NAME`): initialising a `static final` field costs one operation
//!     whatever the table's size (measured, leekwars-bloom `docs/bench.md` Q6), and reading
//!     a static field costs nothing.
//!
//! * A call to a `@comptime` function outside build-time code, its arguments literals (after
//!   `@define` substitution, [`crate::unroll`] and folding), is evaluated at build time the
//!   same way: `mask(3)` becomes the literal or table of its result. Other arguments are an
//!   error.
//!
//! The table is shared: code that modifies it modifies it for the rest of the fight, as with
//! a global.

use std::collections::{HashMap, HashSet};

use leekscript_runtime::LogEntry;
use leekscript_runtime::value::Value;
use leekscript_syntax::ast::*;
use leekscript_syntax::span::Span;
use leekscript_syntax::{Program, Version};
use leekscript_vm::{Ai, AiOptions, CompileOptions as VmOptions, NoHost, compile as vm_compile};

use crate::compile::Error;
use crate::print::{PrintOptions, print_program};
use crate::visit::{VisitMut, walk_expr, walk_program};

/// Name of the generated class holding the `@comptime` tables.
pub const CLASS: &str = "Lsx";

/// Operation budget of the build-time evaluation.
pub const BUDGET: i64 = 2_000_000_000;

fn has(annotations: &[Annotation], name: &str) -> bool {
    annotations.iter().any(|a| a.name.name == name)
}

/// Runs the pass on `program`.
pub fn run(program: &mut Program) -> Vec<Error> {
    let mut errors = Vec::new();
    // The comptime globals, in order.
    let mut globals: Vec<(Ident, Expr, Span)> = Vec::new();
    // Their declared types (kept on the tables: v4 computes the bitwise operators of big
    // integers correctly only on typed values).
    let mut types: HashMap<String, TypeExpr> = HashMap::new();
    for s in &program.statements {
        match &s.kind {
            StmtKind::Global(g) if has(&g.annotations, "comptime") => {
                for item in &g.items {
                    if let Some(t) = &g.ty {
                        types.insert(item.name.name.clone(), t.clone());
                    }
                    match &item.init {
                        Some(e) => globals.push((item.name.clone(), e.clone(), item.span)),
                        None => errors.push(Error::new(
                            format!("@comptime {}: a value is required", item.name.name),
                            item.span,
                        )),
                    }
                }
            }
            StmtKind::Class(c) if c.name.name == CLASS => errors.push(Error::new(
                format!("the class name {CLASS} is reserved for @comptime tables"),
                c.name.span,
            )),
            _ => {}
        }
    }
    // Calls with literal arguments: build-time globals of their own.
    let functions: HashSet<String> = program
        .statements
        .iter()
        .filter_map(|s| match &s.kind {
            StmtKind::Function(f) if has(&f.annotations, "comptime") => Some(f.name.name.clone()),
            _ => None,
        })
        .collect();
    if !functions.is_empty() {
        let mut calls = Calls {
            functions: &functions,
            keys: HashMap::new(),
            globals: Vec::new(),
            errors: &mut errors,
        };
        for s in &mut program.statements {
            let build_time = is_comptime_function(s)
                || matches!(&s.kind, StmtKind::Global(g) if has(&g.annotations, "comptime"));
            if !build_time {
                calls.visit_stmt(s);
            }
        }
        globals.extend(calls.globals);
        if !errors.is_empty() {
            return errors;
        }
    }
    if globals.is_empty() {
        program.statements.retain(|s| !is_comptime_function(s));
        return errors;
    }
    // The build-time program: every declaration (functions, classes), the comptime globals,
    // and the list of their values.
    let mut eval = Program {
        statements: Vec::new(),
        ..program.clone()
    };
    // The functions and classes the values reach (others may read run-time globals).
    let mut roots = HashSet::new();
    for (_, value, _) in &globals {
        roots.extend(crate::shake::expr_names(value));
    }
    eval.statements = crate::shake::reached(&program.statements, roots);
    for (name, value, span) in &globals {
        eval.statements.push(Stmt {
            kind: StmtKind::Global(GlobalDecl {
                annotations: Vec::new(),
                ty: None,
                items: vec![VarItem {
                    name: name.clone(),
                    init: Some(value.clone()),
                    span: *span,
                }],
            }),
            span: *span,
        });
    }
    let span = Span::default();
    eval.statements.push(Stmt {
        kind: StmtKind::Return(ReturnStmt {
            optional: false,
            value: Some(Expr {
                kind: ExprKind::Array(
                    globals
                        .iter()
                        .map(|(n, _, s)| Expr {
                            kind: ExprKind::Ident(n.name.clone()),
                            span: *s,
                        })
                        .collect(),
                ),
                span,
            }),
        }),
        span,
    });
    let first = globals[0].2;
    let lowering = crate::lower::to_v5(&mut eval);
    if let Some(e) = lowering.into_iter().next() {
        errors.push(e);
        return errors;
    }
    let values = match evaluate(&eval) {
        Ok(v) if v.len() == globals.len() => v,
        Ok(_) => {
            errors.push(Error::new("@comptime: evaluation returned no list", first));
            return errors;
        }
        Err(e) => {
            errors.push(Error::new(
                format!("@comptime evaluation failed: {e}"),
                first,
            ));
            return errors;
        }
    };
    // Literals and tables.
    let mut replace: HashMap<String, Expr> = HashMap::new();
    let mut members: Vec<ClassMember> = Vec::new();
    for ((name, _, span), value) in globals.iter().zip(values) {
        let lit = match to_expr(&value, *span) {
            Ok(e) => e,
            Err(what) => {
                errors.push(Error::new(
                    format!("@comptime {}: {what} has no literal form", name.name),
                    *span,
                ));
                continue;
            }
        };
        // A big integer stays a field: its literal is built at every evaluation (17
        // operations, bench Q4), a static field is read for nothing.
        let big = matches!(
            &lit.kind,
            ExprKind::Number(n) if matches!(n.value, NumberValue::BigInteger(_))
        );
        let scalar = !big
            && matches!(
                lit.kind,
                ExprKind::Number(_) | ExprKind::String(_) | ExprKind::Bool(_) | ExprKind::Null
            );
        if scalar {
            replace.insert(name.name.clone(), lit);
            continue;
        }
        replace.insert(
            name.name.clone(),
            Expr {
                kind: ExprKind::Member {
                    object: Box::new(Expr {
                        kind: ExprKind::Ident(CLASS.into()),
                        span: *span,
                    }),
                    name: name.clone(),
                    optional: false,
                },
                span: *span,
            },
        );
        members.push(ClassMember {
            annotations: Vec::new(),
            access: None,
            static_span: Some(*span),
            final_span: Some(*span),
            kind: MemberKind::Field {
                ty: types.get(&name.name).cloned().or_else(|| {
                    big.then(|| TypeExpr {
                        kind: TypeKind::Named("big_integer".into()),
                        span: *span,
                    })
                }),
                name: name.clone(),
                init: Some(lit),
            },
            span: *span,
        });
    }
    if !errors.is_empty() {
        return errors;
    }
    program.statements.retain(|s| {
        !is_comptime_function(s)
            && !matches!(&s.kind, StmtKind::Global(g) if has(&g.annotations, "comptime"))
    });
    let mut sub = Replace {
        values: &replace,
        errors: &mut errors,
    };
    walk_program(&mut sub, program);
    if !members.is_empty() {
        program.statements.insert(
            0,
            Stmt {
                kind: StmtKind::Class(Box::new(ClassDecl {
                    annotations: Vec::new(),
                    name: Ident {
                        name: CLASS.into(),
                        span: first,
                    },
                    type_params: Vec::new(),
                    extends: None,
                    members,
                    enum_constants: None,
                    interface: false,
                    implements: Vec::new(),
                })),
                span: first,
            },
        );
    }
    errors
}

/// `e` evaluated at build time with the functions, classes and globals of `decls` it reaches: its literal form (a scalar or an array, map, … of literals).
pub(crate) fn evaluate_expr(decls: &Program, e: &Expr) -> Result<Expr, String> {
    evaluate_with(decls, e, Version::V5, "", true)
}

/// [`evaluate_expr`] with the semantics of `version` (4 or 5): the program lowered as the
/// output of that version is (`source`: the text the spans of `decls` refer to).
pub(crate) fn evaluate_expr_in(
    decls: &Program,
    e: &Expr,
    version: Version,
    source: &str,
) -> Result<Expr, String> {
    evaluate_with(decls, e, version, source, false)
}

/// The evaluation; `globals`: the globals of `decls` that `e` reaches are kept.
fn evaluate_with(
    decls: &Program,
    e: &Expr,
    version: Version,
    source: &str,
    globals: bool,
) -> Result<Expr, String> {
    let span = Span::default();
    let mut eval = Program {
        statements: crate::shake::reached_with(
            &decls.statements,
            crate::shake::expr_names(e),
            globals,
        ),
        ..decls.clone()
    };
    // `@inline` (the optimiser's) is nothing to the evaluator.
    for s in &mut eval.statements {
        if let StmtKind::Function(f) = &mut s.kind {
            f.annotations.retain(|a| a.name.name != "inline");
        }
    }
    eval.statements.push(Stmt {
        kind: StmtKind::Return(ReturnStmt {
            optional: false,
            value: Some(Expr {
                kind: ExprKind::Array(vec![e.clone()]),
                span,
            }),
        }),
        span,
    });
    let lowering = if version.number() >= 5 {
        crate::lower::to_v5(&mut eval)
    } else {
        let mut errors = crate::lower::methods_to_v4(&mut eval, source, false);
        errors.extend(crate::lower::to_v4(&mut eval));
        errors
    };
    if let Some(err) = lowering.into_iter().next() {
        return Err(err.message);
    }
    let v = evaluate_in(&eval, version)?;
    to_expr(v.first().ok_or("no value")?, e.span)
}

fn is_comptime_function(s: &Stmt) -> bool {
    matches!(&s.kind, StmtKind::Function(f) if has(&f.annotations, "comptime"))
}

/// Runs the build-time program; returns the values of its result list.
fn evaluate(program: &Program) -> Result<Vec<Value>, String> {
    evaluate_in(program, Version::V5)
}

/// [`evaluate`] in `version`.
fn evaluate_in(program: &Program, version: Version) -> Result<Vec<Value>, String> {
    let text = print_program(program, &PrintOptions { version })
        .map_err(|e| e.to_string())?
        .text;
    let compiled = vm_compile(
        &text,
        &VmOptions {
            version,
            strict: false,
            manifest: None,
            name: "comptime",
        },
    );
    if let Some(d) = compiled.diagnostics.iter().find(|d| d.is_error()) {
        let (_, pos) = compiled.locate(d);
        let line = text
            .lines()
            .nth(pos.line.saturating_sub(1) as usize)
            .unwrap_or("");
        return Err(format!("{} in `{}`", d.code.name(), line.trim()));
    }
    let options = AiOptions {
        max_depth: 1000,
        ..AiOptions::default()
    };
    let mut ai = Ai::new(&compiled, &options).map_err(|e| e.to_string())?;
    ai.ctx_mut().ops.set_limit(BUDGET);
    ai.init(&mut NoHost).map_err(|e| format!("{e:?}"))?;
    let turn = ai.run_turn(&mut NoHost, BUDGET);
    if let Some(e) = turn.error {
        return Err(format!("{e:?}{}", turn.trace.unwrap_or_default()));
    }
    // A logged error lets the run go on with a value the author did not mean (a v5 method
    // run in v4 is `UNKNOWN_FIELD`, then the array is left as it was).
    if let Some(LogEntry::System { code, trace, .. }) = turn
        .logs
        .iter()
        .find(|l| matches!(l, LogEntry::System { error: true, .. }))
    {
        return Err(format!("{}{trace}", code.name()));
    }
    match turn.result {
        Value::Array(a) => Ok(a.to_vec()),
        _ => Err("no result".into()),
    }
}

// -- values to literals ----------------------------------------------------------------------------

pub(crate) fn number(raw: String, negative: bool, value: NumberValue, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Number(NumberLit {
            raw,
            negative,
            value,
        }),
        span,
    }
}

/// A string literal whose value is `s`: single quotes (no v5 interpolation) unless `s` holds a
/// `'`; double quotes then, refused if `s` also holds `${`.
pub(crate) fn string(s: &str, span: Span) -> Result<Expr, String> {
    let single = !s.contains('\'');
    if !single && s.contains("${") {
        return Err("a string holding both ' and ${".into());
    }
    let quote = if single { '\'' } else { '"' };
    let mut raw = String::from(quote);
    for c in s.chars() {
        match c {
            '\\' => raw.push_str("\\\\"),
            '"' if !single => raw.push_str("\\\""),
            '\n' => raw.push_str("\\n"),
            '\t' => raw.push_str("\\t"),
            c => raw.push(c),
        }
    }
    raw.push(quote);
    Ok(Expr {
        kind: ExprKind::String(StringLit {
            raw,
            value: s.to_string(),
        }),
        span,
    })
}

/// The literal expression of a build-time value.
fn to_expr(v: &Value, span: Span) -> Result<Expr, String> {
    let e = |kind| Expr { kind, span };
    Ok(match v {
        Value::Null => e(ExprKind::Null),
        Value::Bool(b) => e(ExprKind::Bool(*b)),
        Value::Int(i) => number(
            i.unsigned_abs().to_string(),
            *i < 0,
            NumberValue::Integer(*i),
            span,
        ),
        Value::Real(r) => {
            if !r.is_finite() {
                return Err(format!("the real {r}"));
            }
            let mut raw = format!("{}", r.abs());
            if !raw.contains('.') {
                raw.push_str(".0");
            }
            number(raw, r.is_sign_negative(), NumberValue::Real(*r), span)
        }
        Value::Big(b) => {
            let text = b.value.to_string();
            let (negative, digits) = match text.strip_prefix('-') {
                Some(d) => (true, d.to_string()),
                None => (false, text.clone()),
            };
            number(
                format!("{digits}L"),
                negative,
                NumberValue::BigInteger(text),
                span,
            )
        }
        Value::Str(s) => string(&s.to_string_lossy(), span)?,
        Value::Array(a) => e(ExprKind::Array(
            a.to_vec()
                .iter()
                .map(|x| to_expr(x, span))
                .collect::<Result<_, _>>()?,
        )),
        Value::Map(m) => e(ExprKind::Map(
            m.entries()
                .iter()
                .map(|(k, x)| {
                    Ok(MapEntry {
                        key: to_expr(k, span)?,
                        value: to_expr(x, span)?,
                    })
                })
                .collect::<Result<_, String>>()?,
        )),
        Value::Set(s) => e(ExprKind::Set(
            s.values()
                .iter()
                .map(|x| to_expr(x, span).map(SetItem::Value))
                .collect::<Result<_, _>>()?,
        )),
        Value::Object(o) => e(ExprKind::Object(
            o.fields()
                .iter()
                .map(|(k, f)| {
                    Ok(ObjectField {
                        key: Ident {
                            name: k.to_string_lossy(),
                            span,
                        },
                        value: to_expr(&f.value, span)?,
                    })
                })
                .collect::<Result<_, String>>()?,
        )),
        Value::Legacy(_) => return Err("a legacy array".into()),
        Value::Interval(_) => return Err("an interval".into()),
        Value::Instance(_) => return Err("a class instance".into()),
        Value::Class(_) => return Err("a class".into()),
        _ => return Err("a function".into()),
    })
}

/// Prefix of the build-time globals holding calls' results.
const CALL: &str = "__lsxCall";

/// Replaces the calls of `@comptime` functions by build-time globals.
struct Calls<'a> {
    functions: &'a HashSet<String>,
    /// Call (function and literal arguments) → its global.
    keys: HashMap<String, String>,
    globals: Vec<(Ident, Expr, Span)>,
    errors: &'a mut Vec<Error>,
}

impl VisitMut for Calls<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        let ExprKind::Call { callee, args } = &e.kind else {
            walk_expr(self, e);
            return;
        };
        let ExprKind::Ident(f) = &callee.kind else {
            walk_expr(self, e);
            return;
        };
        if !self.functions.contains(f) {
            walk_expr(self, e);
            return;
        }
        let mut literals = Vec::with_capacity(args.len());
        for a in args {
            match crate::unroll::literal(a) {
                Some(l) => literals.push(l),
                None => {
                    self.errors.push(Error::new(
                        format!("@comptime {f}: the arguments of a call must be literals"),
                        a.span,
                    ));
                    return;
                }
            }
        }
        let key = format!(
            "{f}({})",
            literals
                .iter()
                .map(|l| format!("{:?}", l.kind))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let n = self.keys.len();
        let name = self
            .keys
            .entry(key)
            .or_insert_with(|| {
                let name = format!("{CALL}{n}");
                self.globals.push((
                    Ident {
                        name: name.clone(),
                        span: e.span,
                    },
                    Expr {
                        kind: ExprKind::Call {
                            callee: callee.clone(),
                            args: literals,
                        },
                        span: e.span,
                    },
                    e.span,
                ));
                name
            })
            .clone();
        e.kind = ExprKind::Ident(name);
    }
}

struct Replace<'a> {
    values: &'a HashMap<String, Expr>,
    errors: &'a mut Vec<Error>,
}

impl VisitMut for Replace<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Binary { op, left, .. } = &e.kind
            && op.is_assignment()
            && let ExprKind::Ident(n) = &left.kind
            && self.values.contains_key(n)
        {
            self.errors.push(Error::new(
                format!("@comptime {n} cannot be assigned"),
                e.span,
            ));
            return;
        }
        if let ExprKind::Ident(n) = &e.kind {
            if let Some(v) = self.values.get(n) {
                *e = Expr {
                    kind: v.kind.clone(),
                    span: e.span,
                };
            }
            return;
        }
        walk_expr(self, e);
    }
}
