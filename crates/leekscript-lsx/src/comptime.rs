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
//! The table is shared: code that modifies it modifies it for the rest of the fight, as with
//! a global.

use std::collections::HashMap;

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
    for s in &program.statements {
        match &s.kind {
            StmtKind::Global(g) if has(&g.annotations, "comptime") => {
                for item in &g.items {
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
    for s in &program.statements {
        if matches!(s.kind, StmtKind::Function(_) | StmtKind::Class(_)) {
            eval.statements.push(s.clone());
        }
    }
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
        let scalar = matches!(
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
                ty: None,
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
                })),
                span: first,
            },
        );
    }
    errors
}

fn is_comptime_function(s: &Stmt) -> bool {
    matches!(&s.kind, StmtKind::Function(f) if has(&f.annotations, "comptime"))
}

/// Runs the build-time program; returns the values of its result list.
fn evaluate(program: &Program) -> Result<Vec<Value>, String> {
    let text = print_program(
        program,
        &PrintOptions {
            version: Version::V5,
        },
    )
    .map_err(|e| e.to_string())?
    .text;
    let compiled = vm_compile(
        &text,
        &VmOptions {
            version: Version::V5,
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
