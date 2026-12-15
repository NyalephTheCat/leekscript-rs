//! Payload enums (algebraic data types), and Option / Result from the prelude.
//!
//! ```text
//! enum Shape { Circle(r), Rect(w, h), Empty
//!     area() { return match (this) { Circle(r) -> PI * r * r, Rect(w, h) -> w * h, Empty -> 0 } }
//! }
//! var s = Circle(2)            // or Shape.Circle(2)
//! s.area()
//! ```
//!
//! - A value is a tagged array: `Circle(2)` is `[0, 2]`, `Empty` is `[2]`. `Option` is
//!   null-based: `Some(x)` is `x`, `None` is `null` (an Option cannot hold null).
//! - `match` on variants binds their fields (`_` skips one) and becomes a `match` on the tag
//!   (a ternary on `!= null` for an Option); without `_`, every variant must be covered. A
//!   subject other than a variable is first stored in one (the match being a whole initialiser,
//!   assigned value, returned value or statement).
//! - The enum's methods become functions taking the value first (`Shape_area(s)`); a call
//!   `x.m()` resolves by `x`'s static type: declared (`Shape s`, `Option<Cell> f()`), built
//!   (`Circle(2)`), or that of everything an untyped local is given. A call to an enum's method
//!   on a value whose type is not known is an error.
//! - Variants are named bare when the name is not otherwise declared and belongs to one enum.
//! - The types become `any`.

use std::collections::{HashMap, HashSet};

use leekscript_analysis::{NodeId, analyze_program};
use leekscript_syntax::Span;
use leekscript_syntax::ast::*;

use crate::compile::Error;
use crate::operators::{Classes, infer_locals, table};
use crate::visit::*;

/// The prelude's include name.
pub const PRELUDE_NAME: &str = "lsx:prelude";
/// The prelude (Option, Result).
pub const PRELUDE: &str = include_str!("prelude.lsx");
/// The names that bring the prelude in.
pub const PRELUDE_WORDS: &[&str] = &["Option", "Result", "Some", "None", "Ok", "Err"];

/// The value parameter of the enums' methods.
const THIS: &str = "__lsxThis";
/// The call an lsx `e?` is parsed as.
const TRY: &str = "__lsxTry";
/// Prefix of the values tested by `?`.
const TRIED: &str = "__lsxT";
/// Prefix of the stored `match` subjects.
const SUBJECT: &str = "__lsxM";
/// Rounds of analysis and method resolution.
const ROUNDS: usize = 8;

/// Whether `text` names one of the prelude's types or variants (outside a declaration of it).
pub fn uses_prelude(text: &str) -> bool {
    let words: HashSet<&str> = text
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .collect();
    let declares = text.contains("enum Option") || text.contains("enum Result");
    !declares && PRELUDE_WORDS.iter().any(|w| words.contains(w))
}

struct Variant {
    name: String,
    /// The declaration's name.
    span: Span,
    fields: usize,
}

struct Adt {
    name: String,
    variants: Vec<Variant>,
    /// Option: `Some(x)` is `x`, `None` is null.
    nullable: bool,
    /// Instance method → function.
    methods: HashMap<String, String>,
    /// Static method → function.
    statics: HashMap<String, String>,
}

impl Adt {
    fn variant(&self, name: &str) -> Option<usize> {
        self.variants.iter().position(|v| v.name == name)
    }
}

fn ident(name: &str, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Ident(name.to_string()),
        span,
    }
}

fn int(i: i64, span: Span) -> Expr {
    crate::comptime::number(i.to_string(), false, NumberValue::Integer(i), span)
}

fn paren(e: Expr) -> Expr {
    let span = e.span;
    Expr {
        kind: ExprKind::Paren(Box::new(e)),
        span,
    }
}

fn any(span: Span) -> TypeExpr {
    TypeExpr {
        kind: TypeKind::Named("any".into()),
        span,
    }
}

/// Lowers the payload enums of `program` (spans in `source`).
/// `links` gets each variant use → the variant's declaration (go to definition).
pub fn run(program: &mut Program, source: &str, links: &mut Vec<(Span, Span)>) -> Vec<Error> {
    let mut errors = Vec::new();
    let mut taken = crate::scalars::words(program);
    let mut fresh = |base: &str| {
        let mut n = base.to_string();
        while !taken.insert(n.clone()) {
            n.push('_');
        }
        n
    };
    // 1. The payload enums.
    let mut adts: Vec<Adt> = Vec::new();
    for s in &program.statements {
        let StmtKind::Class(c) = &s.kind else {
            continue;
        };
        let Some(consts) = &c.enum_constants else {
            continue;
        };
        if !consts.iter().any(|k| k.fields.is_some()) {
            continue;
        }
        for k in consts {
            if k.value.is_some() {
                errors.push(Error::new(
                    format!(
                        "payload enum {}: {} cannot have a value",
                        c.name.name, k.name.name
                    ),
                    k.span,
                ));
            }
        }
        let mut adt = Adt {
            name: c.name.name.clone(),
            variants: consts
                .iter()
                .map(|k| Variant {
                    name: k.name.name.clone(),
                    span: k.name.span,
                    fields: k.fields.as_ref().map_or(0, Vec::len),
                })
                .collect(),
            nullable: false,
            methods: HashMap::new(),
            statics: HashMap::new(),
        };
        adt.nullable = adt.name == "Option"
            && adt.variants.len() == 2
            && adt.variants[0].fields == 1
            && adt.variants[1].fields == 0;
        for m in &c.members {
            match &m.kind {
                MemberKind::Method { name, .. } => {
                    let f = fresh(&format!("{}_{}", adt.name, name.name));
                    if m.static_span.is_some() {
                        adt.statics.insert(name.name.clone(), f);
                    } else {
                        adt.methods.insert(name.name.clone(), f);
                    }
                }
                _ => errors.push(Error::new(
                    format!("payload enum {}: methods only", adt.name),
                    m.span,
                )),
            }
        }
        adts.push(adt);
    }
    if adts.is_empty() || !errors.is_empty() {
        return errors;
    }
    let by_name: HashMap<String, usize> = adts
        .iter()
        .enumerate()
        .map(|(k, a)| (a.name.clone(), k))
        .collect();

    // 2. Bare variant names.
    let mut declared = HashSet::new();
    collect_declared(program, &mut declared);
    let mut bare: HashMap<String, Option<usize>> = HashMap::new();
    for (k, a) in adts.iter().enumerate() {
        for v in &a.variants {
            bare.entry(v.name.clone())
                .and_modify(|e| *e = None)
                .or_insert(Some(k));
        }
    }
    let bare: HashMap<String, String> = bare
        .into_iter()
        .filter(|(n, k)| k.is_some() && !declared.contains(n))
        .map(|(n, k)| (n, adts[k.unwrap()].name.clone()))
        .collect();
    walk_program(&mut Qualify { bare: &bare }, program);

    // 3. Enums → classes (for the analysis) and functions.
    let mut out = Vec::with_capacity(program.statements.len());
    for s in std::mem::take(&mut program.statements) {
        let StmtKind::Class(c) = &s.kind else {
            out.push(s);
            continue;
        };
        let Some(&k) = by_name.get(&c.name.name) else {
            out.push(s);
            continue;
        };
        let StmtKind::Class(c) = s.kind else {
            unreachable!()
        };
        let adt = &adts[k];
        let span = c.name.span;
        let ty = TypeExpr {
            kind: TypeKind::Named(adt.name.clone()),
            span,
        };
        let mut members = Vec::new();
        for v in &adt.variants {
            let kind = if v.fields == 0 {
                MemberKind::Field {
                    ty: Some(ty.clone()),
                    name: Ident {
                        name: v.name.clone(),
                        span,
                    },
                    init: Some(Expr {
                        kind: ExprKind::Null,
                        span,
                    }),
                }
            } else {
                MemberKind::Method {
                    ret: Some(ty.clone()),
                    name: Ident {
                        name: v.name.clone(),
                        span,
                    },
                    params: (0..v.fields)
                        .map(|i| Param {
                            ty: None,
                            reference: None,
                            name: Ident {
                                name: format!("f{i}"),
                                span,
                            },
                            default: None,
                            span,
                        })
                        .collect(),
                    guard: None,
                    body: Block {
                        statements: vec![Stmt {
                            kind: StmtKind::Return(ReturnStmt {
                                optional: false,
                                value: Some(Expr {
                                    kind: ExprKind::Null,
                                    span,
                                }),
                            }),
                            span,
                        }],
                        span,
                    },
                }
            };
            members.push(ClassMember {
                annotations: Vec::new(),
                access: None,
                static_span: Some(span),
                final_span: None,
                kind,
                span,
            });
        }
        let mut functions = Vec::new();
        for m in c.members {
            let MemberKind::Method {
                ret,
                name,
                params,
                body,
                ..
            } = m.kind
            else {
                continue;
            };
            let is_static = m.static_span.is_some();
            let fname = if is_static {
                adt.statics[&name.name].clone()
            } else {
                adt.methods[&name.name].clone()
            };
            let mut all = Vec::new();
            if !is_static {
                all.push(Param {
                    ty: Some(ty.clone()),
                    reference: None,
                    name: Ident {
                        name: THIS.into(),
                        span: name.span,
                    },
                    default: None,
                    span: name.span,
                });
            }
            all.extend(params);
            let mut body = body;
            let mut this = This { adt, is_static };
            this.visit_block(&mut body);
            functions.push(Stmt {
                kind: StmtKind::Function(Box::new(FunctionDecl {
                    annotations: m.annotations,
                    name: Ident {
                        name: fname,
                        span: name.span,
                    },
                    type_params: Vec::new(),
                    params: all,
                    ret: ret.map(ReturnSpec::Type),
                    body,
                })),
                span: m.span,
            });
        }
        out.push(Stmt {
            kind: StmtKind::Class(Box::new(ClassDecl {
                annotations: Vec::new(),
                name: c.name,
                type_params: Vec::new(),
                extends: None,
                members,
                enum_constants: None,
                interface: false,
                implements: Vec::new(),
            })),
            span: s.span,
        });
        out.extend(functions);
    }
    program.statements = out;
    walk_program(
        &mut Statics {
            adts: &adts,
            by_name: &by_name,
        },
        program,
    );

    // 4. Matches.
    let mut lift = LiftSubjects {
        adts: &adts,
        by_name: &by_name,
        fresh: &mut fresh,
    };
    lift.list(&mut program.statements);
    walk_program(&mut lift, program);
    let mut lower = LowerMatch {
        adts: &adts,
        by_name: &by_name,
        errors: &mut errors,
    };
    walk_program(&mut lower, program);
    if !errors.is_empty() {
        return errors;
    }

    // 5. Method calls, by static type.
    let names: HashSet<&str> = adts
        .iter()
        .flat_map(|a| a.methods.keys().map(String::as_str))
        .collect();
    let class_methods = class_method_names(program, &by_name);
    let (ops, _) = table(program);
    let mut unresolved = Vec::new();
    for _ in 0..ROUNDS {
        let a = analyze_program(program, source, 5, false);
        let locals = infer_locals(program, &a, &ops);
        let mut calls = Calls {
            classes: Classes {
                a: &a,
                locals: &locals,
                operators: &ops,
            },
            adts: &adts,
            by_name: &by_name,
            names: &names,
            class_methods: &class_methods,
            rewrites: HashMap::new(),
            unresolved: Vec::new(),
        };
        walk_program(&mut calls, program);
        unresolved = calls.unresolved;
        if calls.rewrites.is_empty() {
            break;
        }
        let rewrites = calls.rewrites;
        walk_program(&mut ApplyCalls { rewrites }, program);
    }
    for (name, span) in unresolved {
        errors.push(Error::new(
            format!(
                "`.{name}()`: the type of this value is not known (declare it, e.g. `Option x = …`)"
            ),
            span,
        ));
    }
    if !errors.is_empty() {
        return errors;
    }

    // 5b. `e?`.
    let a = analyze_program(program, source, 5, false);
    let locals = infer_locals(program, &a, &ops);
    let mut kinds = TryKinds {
        classes: Classes {
            a: &a,
            locals: &locals,
            operators: &ops,
        },
        adts: &adts,
        by_name: &by_name,
        kinds: HashMap::new(),
    };
    walk_program(&mut kinds, program);
    let kinds = kinds.kinds;
    let mut tries = Tries {
        kinds: &kinds,
        adts: &adts,
        fresh: &mut fresh,
        errors: &mut errors,
    };
    tries.list(&mut program.statements);
    walk_program(&mut tries, program);
    walk_program(&mut LeftTries(&mut errors), program);
    if !errors.is_empty() {
        return errors;
    }

    // 6. Values, types; the classes go.
    let mut values = Values {
        adts: &adts,
        by_name: &by_name,
        errors: &mut errors,
        links,
    };
    walk_program(&mut values, program);
    program
        .statements
        .retain(|s| !matches!(&s.kind, StmtKind::Class(c) if by_name.contains_key(&c.name.name)));
    drop_unused_prelude(program, &adts);
    errors
}

/// The names declared other than as an enum variant: functions, classes, globals, variables,
/// parameters, loop variables.
pub(crate) fn collect_declared(program: &mut Program, out: &mut HashSet<String>) {
    struct Collect<'a>(&'a mut HashSet<String>);
    impl VisitMut for Collect<'_> {
        fn visit_stmt(&mut self, s: &mut Stmt) {
            match &s.kind {
                StmtKind::Function(f) => {
                    self.0.insert(f.name.name.clone());
                }
                StmtKind::Class(c) => {
                    self.0.insert(c.name.name.clone());
                }
                StmtKind::Global(g) => self.0.extend(g.items.iter().map(|i| i.name.name.clone())),
                StmtKind::Var(v) => self.0.extend(v.items.iter().map(|i| i.name.name.clone())),
                StmtKind::ForIn(f) => {
                    self.0.extend(f.key.iter().map(|b| b.name.name.clone()));
                    self.0.insert(f.value.name.name.clone());
                }
                _ => {}
            }
            walk_stmt(self, s);
        }
        fn visit_param(&mut self, p: &mut Param) {
            self.0.insert(p.name.name.clone());
            walk_param(self, p);
        }
        fn visit_expr(&mut self, e: &mut Expr) {
            if let ExprKind::Lambda(l) = &e.kind {
                self.0.extend(l.params.iter().map(|p| p.name.name.clone()));
            }
            walk_expr(self, e);
        }
    }
    walk_program(&mut Collect(out), program);
}

/// `Circle(2)` → `Shape.Circle(2)`, `Empty` → `Shape.Empty`; `Option<T>` → `Option`.
struct Qualify<'a> {
    bare: &'a HashMap<String, String>,
}

fn member(object: &str, name: &str, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Member {
            object: Box::new(ident(object, span)),
            name: Ident {
                name: name.to_string(),
                span,
            },
            optional: false,
        },
        span,
    }
}

impl VisitMut for Qualify<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &e.kind
            && let Some(adt) = self.bare.get(n)
        {
            *e = member(adt, n, e.span);
            return;
        }
        walk_expr(self, e);
    }

    fn visit_type(&mut self, t: &mut TypeExpr) {
        if let TypeKind::Generic { name, .. } = &t.kind
            && (name == "Option" || name == "Result")
        {
            t.kind = TypeKind::Named(name.clone());
        }
    }
}

/// In an enum's method: `this` → the value parameter, `m()` → `E_m(value)`, `s()` → `E_s()`.
struct This<'a> {
    adt: &'a Adt,
    is_static: bool,
}

impl VisitMut for This<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        match &mut e.kind {
            ExprKind::This if !self.is_static => e.kind = ExprKind::Ident(THIS.into()),
            ExprKind::Call { callee, args } => {
                if let ExprKind::Ident(n) = &callee.kind {
                    if let Some(f) = self.adt.statics.get(n) {
                        callee.kind = ExprKind::Ident(f.clone());
                    } else if let Some(f) = self.adt.methods.get(n)
                        && !self.is_static
                    {
                        callee.kind = ExprKind::Ident(f.clone());
                        args.insert(0, ident(THIS, callee.span));
                    }
                }
            }
            _ => {}
        }
    }
}

/// `E.s(…)` → `E_s(…)` (static methods).
struct Statics<'a> {
    adts: &'a [Adt],
    by_name: &'a HashMap<String, usize>,
}

impl VisitMut for Statics<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        if let ExprKind::Call { callee, .. } = &mut e.kind
            && let ExprKind::Member { object, name, .. } = &callee.kind
            && let ExprKind::Ident(o) = &object.kind
            && let Some(&k) = self.by_name.get(o)
            && let Some(f) = self.adts[k].statics.get(&name.name)
        {
            callee.kind = ExprKind::Ident(f.clone());
        }
    }
}

/// `(enum, variant, field patterns)` of a variant pattern `E.V(a, b)` / `E.V`.
fn pattern<'e>(
    p: &'e Expr,
    adts: &[Adt],
    by_name: &HashMap<String, usize>,
) -> Option<(usize, usize, &'e [Expr])> {
    let (target, args): (&Expr, &[Expr]) = match &p.kind {
        ExprKind::Call { callee, args } => (callee, args),
        _ => (p, &[]),
    };
    let ExprKind::Member { object, name, .. } = &target.kind else {
        return None;
    };
    let ExprKind::Ident(o) = &object.kind else {
        return None;
    };
    let k = *by_name.get(o)?;
    let v = adts[k].variant(&name.name)?;
    Some((k, v, args))
}

fn is_adt_match(m: &MatchExpr, adts: &[Adt], by_name: &HashMap<String, usize>) -> bool {
    m.arms
        .iter()
        .flat_map(|a| a.patterns.iter().flatten())
        .any(|p| pattern(p, adts, by_name).is_some())
}

/// Stores a match subject that is not a variable (the match being a whole statement value).
struct LiftSubjects<'a, F: FnMut(&str) -> String> {
    adts: &'a [Adt],
    by_name: &'a HashMap<String, usize>,
    fresh: &'a mut F,
}

impl<F: FnMut(&str) -> String> LiftSubjects<'_, F> {
    fn list(&mut self, stmts: &mut Vec<Stmt>) {
        let mut k = 0;
        while k < stmts.len() {
            let span = stmts[k].span;
            let slot: Option<&mut Expr> = match &mut stmts[k].kind {
                StmtKind::Var(d) => d.items.first_mut().and_then(|i| i.init.as_mut()),
                StmtKind::Return(r) => r.value.as_mut(),
                StmtKind::Expr(e) => match &mut e.kind {
                    ExprKind::Binary {
                        op: BinaryOp::Assign,
                        left,
                        right,
                        ..
                    } if matches!(left.kind, ExprKind::Ident(_)) => Some(&mut **right),
                    _ => Some(e),
                },
                _ => None,
            };
            let mut lifted = None;
            if let Some(e) = slot {
                let e = match &mut e.kind {
                    ExprKind::Paren(x) => &mut **x,
                    _ => e,
                };
                if let ExprKind::Match(m) = &mut e.kind
                    && is_adt_match(m, self.adts, self.by_name)
                    && !matches!(m.subject.kind, ExprKind::Ident(_))
                {
                    let name = (self.fresh)(SUBJECT);
                    let subject = std::mem::replace(&mut m.subject, ident(&name, span));
                    lifted = Some(Stmt {
                        kind: StmtKind::Var(VarDecl {
                            annotations: Vec::new(),
                            kind: DeclKind::Var(span),
                            items: vec![VarItem {
                                name: Ident { name, span },
                                init: Some(subject),
                                span,
                            }],
                        }),
                        span,
                    });
                }
            }
            if let Some(l) = lifted {
                stmts.insert(k, l);
                k += 1;
            }
            k += 1;
        }
    }
}

impl<F: FnMut(&str) -> String> VisitMut for LiftSubjects<'_, F> {
    fn visit_block(&mut self, b: &mut Block) {
        self.list(&mut b.statements);
        walk_block(self, b);
    }

    fn visit_body(&mut self, b: &mut Body) {
        if let Body::Single(s) = b {
            let mut stmts = vec![(**s).clone()];
            self.list(&mut stmts);
            if stmts.len() > 1 {
                *b = Body::Block(Block {
                    span: stmts[0].span,
                    statements: stmts,
                });
            }
        }
        walk_body(self, b);
    }
}

/// Replaces pattern bindings by the field reads.
struct Bind<'a> {
    fields: &'a HashMap<String, Expr>,
    errors: &'a mut Vec<Error>,
}

impl VisitMut for Bind<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Binary { op, left, .. } = &e.kind
            && op.is_assignment()
            && matches!(&left.kind, ExprKind::Ident(n) if self.fields.contains_key(n))
        {
            self.errors
                .push(Error::new("a pattern binding cannot be assigned", e.span));
        }
        if let ExprKind::Lambda(l) = &e.kind
            && l.params
                .iter()
                .any(|p| self.fields.contains_key(&p.name.name))
        {
            return;
        }
        if let ExprKind::Ident(n) = &e.kind
            && let Some(f) = self.fields.get(n)
        {
            let span = e.span;
            *e = f.clone();
            e.span = span;
            return;
        }
        walk_expr(self, e);
    }
}

struct LowerMatch<'a> {
    adts: &'a [Adt],
    by_name: &'a HashMap<String, usize>,
    errors: &'a mut Vec<Error>,
}

impl LowerMatch<'_> {
    fn lower(&mut self, m: MatchExpr, span: Span) -> Expr {
        let subject = m.subject;
        if !matches!(subject.kind, ExprKind::Ident(_)) {
            self.errors.push(Error::new(
                "match on an enum with fields: put the value in a variable first",
                subject.span,
            ));
            return Expr {
                kind: ExprKind::Null,
                span,
            };
        }
        let mut adt = None;
        let mut covered = HashSet::new();
        let mut default = None;
        // (tags, value) per arm.
        let mut arms: Vec<(Vec<usize>, Expr)> = Vec::new();
        for arm in m.arms {
            let Some(patterns) = arm.patterns else {
                default = Some(arm.value);
                continue;
            };
            let mut tags = Vec::new();
            let mut fields = HashMap::new();
            for p in &patterns {
                let Some((k, v, binds)) = pattern(p, self.adts, self.by_name) else {
                    self.errors.push(Error::new(
                        "this pattern is not a variant of the matched enum",
                        p.span,
                    ));
                    continue;
                };
                if *adt.get_or_insert(k) != k {
                    self.errors.push(Error::new(
                        "the patterns of a match name variants of one enum",
                        p.span,
                    ));
                    continue;
                }
                let a = &self.adts[k];
                let want = a.variants[v].fields;
                if !binds.is_empty() && binds.len() != want {
                    self.errors.push(Error::new(
                        format!("{}.{} has {want} fields", a.name, a.variants[v].name),
                        p.span,
                    ));
                    continue;
                }
                if !binds.is_empty() && patterns.len() > 1 {
                    self.errors.push(Error::new(
                        "an arm of several patterns cannot bind fields",
                        p.span,
                    ));
                    continue;
                }
                for (i, b) in binds.iter().enumerate() {
                    match &b.kind {
                        ExprKind::Ident(n) if n == "_" => {}
                        ExprKind::Ident(n) => {
                            let read = if a.nullable {
                                subject.clone()
                            } else {
                                Expr {
                                    kind: ExprKind::Index {
                                        target: Box::new(subject.clone()),
                                        index: Box::new(int(i as i64 + 1, b.span)),
                                        optional: false,
                                    },
                                    span: b.span,
                                }
                            };
                            fields.insert(n.clone(), read);
                        }
                        _ => self
                            .errors
                            .push(Error::new("a field pattern is a name (or `_`)", b.span)),
                    }
                }
                covered.insert(v);
                tags.push(v);
            }
            let mut value = arm.value;
            Bind {
                fields: &fields,
                errors: self.errors,
            }
            .visit_expr(&mut value);
            arms.push((tags, value));
        }
        let Some(k) = adt else {
            return Expr {
                kind: ExprKind::Null,
                span,
            };
        };
        let a = &self.adts[k];
        if default.is_none() && covered.len() < a.variants.len() {
            let missing: Vec<&str> = a
                .variants
                .iter()
                .enumerate()
                .filter(|(i, _)| !covered.contains(i))
                .map(|(_, v)| v.name.as_str())
                .collect();
            self.errors.push(Error::new(
                format!(
                    "match on {} misses {} (add them, or `_`)",
                    a.name,
                    missing.join(", ")
                ),
                span,
            ));
        }
        if a.nullable {
            // Some (0) / None (1).
            let pick = |tag: usize| {
                arms.iter()
                    .find(|(t, _)| t.contains(&tag))
                    .map(|(_, v)| v.clone())
                    .or_else(|| default.clone())
                    .unwrap_or(Expr {
                        kind: ExprKind::Null,
                        span,
                    })
            };
            let cond = Expr {
                kind: ExprKind::Binary {
                    op: BinaryOp::Ne,
                    op_span: span,
                    left: Box::new(subject.clone()),
                    right: Box::new(Expr {
                        kind: ExprKind::Null,
                        span,
                    }),
                },
                span,
            };
            return paren(Expr {
                kind: ExprKind::Ternary {
                    cond: Box::new(cond),
                    then: Box::new(paren(pick(0))),
                    otherwise: Box::new(paren(pick(1))),
                },
                span,
            });
        }
        // `s[0] == a ? A : s[0] == b ? B : …` (the last test dropped when the arms cover
        // every variant).
        let tag = Expr {
            kind: ExprKind::Index {
                target: Box::new(subject),
                index: Box::new(int(0, span)),
                optional: false,
            },
            span,
        };
        let test = |tags: &[i64]| {
            tags.iter()
                .map(|&t| Expr {
                    kind: ExprKind::Binary {
                        op: BinaryOp::Eq,
                        op_span: span,
                        left: Box::new(tag.clone()),
                        right: Box::new(int(t, span)),
                    },
                    span,
                })
                .reduce(|a, b| Expr {
                    kind: ExprKind::Binary {
                        op: BinaryOp::Or,
                        op_span: span,
                        left: Box::new(a),
                        right: Box::new(b),
                    },
                    span,
                })
        };
        let otherwise = match default {
            Some(d) => paren(d),
            None => match arms.pop() {
                Some((_, v)) => paren(v),
                None => Expr {
                    kind: ExprKind::Null,
                    span,
                },
            },
        };
        let arms: Vec<(Vec<i64>, Expr)> = arms
            .into_iter()
            .map(|(t, v)| (t.into_iter().map(|x| x as i64).collect(), v))
            .collect();
        let mut linear = |arms: Vec<(Vec<i64>, Expr)>| {
            let mut chain = otherwise.clone();
            for (tags, value) in arms.into_iter().rev() {
                let Some(cond) = test(&tags) else {
                    continue;
                };
                chain = paren(Expr {
                    kind: ExprKind::Ternary {
                        cond: Box::new(cond),
                        then: Box::new(paren(value)),
                        otherwise: Box::new(chain),
                    },
                    span,
                });
            }
            chain
        };
        if arms.len() < crate::chain::MAX_DEPTH {
            return linear(arms);
        }
        // Too deep for the official compiler: a tree on the tag.
        let less = |k: i64| Expr {
            kind: ExprKind::Binary {
                op: BinaryOp::Lt,
                op_span: span,
                left: Box::new(tag.clone()),
                right: Box::new(int(k, span)),
            },
            span,
        };
        crate::chain::balanced(arms, &less, &mut linear)
    }
}

impl VisitMut for LowerMatch<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        if let ExprKind::Match(m) = &e.kind
            && is_adt_match(m, self.adts, self.by_name)
        {
            let ExprKind::Match(m) = std::mem::replace(&mut e.kind, ExprKind::Null) else {
                unreachable!()
            };
            *e = self.lower(*m, e.span);
        }
    }
}

/// The method names of the program's classes (other than the enums').
fn class_method_names(program: &Program, by_name: &HashMap<String, usize>) -> HashSet<String> {
    let mut out = HashSet::new();
    for s in &program.statements {
        if let StmtKind::Class(c) = &s.kind
            && !by_name.contains_key(&c.name.name)
        {
            for m in &c.members {
                if let MemberKind::Method { name, .. } = &m.kind {
                    out.insert(name.name.clone());
                }
            }
        }
    }
    out
}

struct Calls<'a> {
    classes: Classes<'a>,
    adts: &'a [Adt],
    by_name: &'a HashMap<String, usize>,
    names: &'a HashSet<&'a str>,
    class_methods: &'a HashSet<String>,
    /// Callee node → function.
    rewrites: HashMap<NodeId, String>,
    unresolved: Vec<(String, Span)>,
}

impl VisitMut for Calls<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        let ExprKind::Call { callee, .. } = &e.kind else {
            return;
        };
        let ExprKind::Member {
            object,
            name,
            optional: false,
        } = &callee.kind
        else {
            return;
        };
        let adt = self
            .classes
            .class_of(object)
            .and_then(|c| self.classes.a.classes.get(c))
            .and_then(|info| self.by_name.get(&info.name));
        match adt {
            Some(&k) => match self.adts[k].methods.get(&name.name) {
                Some(f) => {
                    self.rewrites.insert(NodeId::of(e), f.clone());
                }
                None => self.unresolved.push((name.name.clone(), name.span)),
            },
            None if self.names.contains(name.name.as_str())
                && !self.class_methods.contains(&name.name) =>
            {
                self.unresolved.push((name.name.clone(), name.span));
            }
            None => {}
        }
    }
}

struct ApplyCalls {
    rewrites: HashMap<NodeId, String>,
}

impl VisitMut for ApplyCalls {
    fn visit_expr(&mut self, e: &mut Expr) {
        let f = self.rewrites.remove(&NodeId::of(e));
        walk_expr(self, e);
        let Some(f) = f else {
            return;
        };
        if let ExprKind::Call { callee, args } = &mut e.kind {
            // The function at the method name (hover, go to definition).
            let span = match &callee.kind {
                ExprKind::Member { name, .. } => name.span,
                _ => callee.span,
            };
            let old = std::mem::replace(&mut **callee, ident(&f, span));
            if let ExprKind::Member { object, .. } = old.kind {
                args.insert(0, *object);
            }
        }
    }
}

/// Variant values, and the enum types erased.
struct Values<'a> {
    adts: &'a [Adt],
    by_name: &'a HashMap<String, usize>,
    errors: &'a mut Vec<Error>,
    links: &'a mut Vec<(Span, Span)>,
}

impl Values<'_> {
    fn variant(&self, e: &Expr) -> Option<(usize, usize)> {
        let ExprKind::Member { object, name, .. } = &e.kind else {
            return None;
        };
        let ExprKind::Ident(o) = &object.kind else {
            return None;
        };
        let k = *self.by_name.get(o)?;
        Some((k, self.adts[k].variant(&name.name)?))
    }

    /// Links the variant's name in `e` (a member) to its declaration.
    fn link(&mut self, e: &Expr, k: usize, v: usize) {
        if let ExprKind::Member { name, .. } = &e.kind
            && name.span.start < name.span.end
        {
            self.links.push((name.span, self.adts[k].variants[v].span));
        }
    }
}

impl Values<'_> {
    fn is_adt(&self, t: &TypeExpr) -> bool {
        match &t.kind {
            TypeKind::Named(n) | TypeKind::Generic { name: n, .. } => self.by_name.contains_key(n),
            TypeKind::Nullable(x) => self.is_adt(x),
            _ => false,
        }
    }
}

impl VisitMut for Values<'_> {
    fn visit_param(&mut self, p: &mut Param) {
        // Untyped rather than `any` (an `@inline` function needs untyped parameters).
        if p.ty.as_ref().is_some_and(|t| self.is_adt(t)) {
            p.ty = None;
        }
        walk_param(self, p);
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Function(f) = &mut s.kind
            && matches!(&f.ret, Some(ReturnSpec::Type(t)) if self.is_adt(t))
        {
            f.ret = None;
        }
        walk_stmt(self, s);
    }

    fn visit_type(&mut self, t: &mut TypeExpr) {
        match &mut t.kind {
            TypeKind::Named(n) if self.by_name.contains_key(n) => *t = any(t.span),
            TypeKind::Generic { name, .. } if self.by_name.contains_key(name) => *t = any(t.span),
            TypeKind::Array(Some(x)) | TypeKind::Set(Some(x)) | TypeKind::Nullable(x) => {
                self.visit_type(x)
            }
            TypeKind::Map(Some((k, v))) => {
                self.visit_type(k);
                self.visit_type(v);
            }
            TypeKind::Function { params, ret, .. } => {
                params.iter_mut().for_each(|p| self.visit_type(p));
                if let Some(r) = ret {
                    self.visit_type(r);
                }
            }
            TypeKind::Generic { args, .. } | TypeKind::Union(args) => {
                args.iter_mut().for_each(|a| self.visit_type(a));
            }
            _ => {}
        }
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        let span = e.span;
        if let ExprKind::Call { callee, args } = &mut e.kind
            && let Some((k, v)) = self.variant(callee)
        {
            for x in args.iter_mut() {
                self.visit_expr(x);
            }
            let callee = (**callee).clone();
            self.link(&callee, k, v);
            let a = &self.adts[k];
            let want = a.variants[v].fields;
            if args.len() != want {
                self.errors.push(Error::new(
                    format!("{}.{} takes {want} values", a.name, a.variants[v].name),
                    span,
                ));
                return;
            }
            let mut args = std::mem::take(args);
            if a.nullable {
                let x = args.pop().expect("Some has one field");
                if matches!(x.kind, ExprKind::Null) {
                    self.errors.push(Error::new(
                        "Some(null) is None: an Option cannot hold null",
                        span,
                    ));
                }
                *e = paren(x);
            } else {
                args.insert(0, int(v as i64, span));
                e.kind = ExprKind::Array(args);
            }
            return;
        }
        walk_expr(self, e);
        if let Some((k, v)) = self.variant(e) {
            let member = e.clone();
            self.link(&member, k, v);
            let a = &self.adts[k];
            if a.variants[v].fields > 0 {
                self.errors.push(Error::new(
                    format!("{}.{} takes values: call it", a.name, a.variants[v].name),
                    span,
                ));
            } else if a.nullable {
                e.kind = ExprKind::Null;
            } else {
                e.kind = ExprKind::Array(vec![int(v as i64, span)]);
            }
        }
    }
}

/// Removes the prelude's functions nothing calls.
fn drop_unused_prelude(program: &mut Program, adts: &[Adt]) {
    let prelude: HashSet<String> = adts
        .iter()
        .filter(|a| a.name == "Option" || a.name == "Result")
        .flat_map(|a| a.methods.values().chain(a.statics.values()).cloned())
        .collect();
    loop {
        struct Used(HashSet<String>);
        impl VisitMut for Used {
            fn visit_expr(&mut self, e: &mut Expr) {
                if let ExprKind::Ident(n) = &e.kind {
                    self.0.insert(n.clone());
                }
                walk_expr(self, e);
            }
        }
        let mut used = Used(HashSet::new());
        for s in &mut program.statements {
            // A function's own body does not keep it.
            if let StmtKind::Function(f) = &s.kind
                && prelude.contains(&f.name.name)
            {
                let own = f.name.name.clone();
                let mut inner = Used(HashSet::new());
                inner.visit_stmt(s);
                inner.0.remove(&own);
                used.0.extend(inner.0);
                continue;
            }
            used.visit_stmt(s);
        }
        let before = program.statements.len();
        program.statements.retain(|s| {
            !matches!(&s.kind, StmtKind::Function(f)
                if prelude.contains(&f.name.name) && !used.0.contains(&f.name.name))
        });
        if program.statements.len() == before {
            break;
        }
    }
}

/// The operand of a `?` call.
fn tried(e: &Expr) -> Option<&Expr> {
    let e = match &e.kind {
        ExprKind::Paren(x) => x,
        _ => e,
    };
    match &e.kind {
        ExprKind::Call { callee, args } if matches!(&callee.kind, ExprKind::Ident(n) if n == TRY) => {
            args.first()
        }
        _ => None,
    }
}

/// The enum of each `?` operand (by span; `None`: not known).
struct TryKinds<'a> {
    classes: Classes<'a>,
    adts: &'a [Adt],
    by_name: &'a HashMap<String, usize>,
    kinds: HashMap<Span, Option<usize>>,
}

impl VisitMut for TryKinds<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let Some(x) = tried(e) {
            let k = self
                .classes
                .class_of(x)
                .and_then(|c| self.classes.a.classes.get(c))
                .and_then(|info| self.by_name.get(&info.name).copied())
                .filter(|&k| self.adts[k].nullable || self.adts[k].name == "Result");
            self.kinds.insert(x.span, k);
        }
        walk_expr(self, e);
    }
}

/// `var v = f()?` → `var t = f(); if (t == null) return null; var v = t;` (Option) /
/// `if (t[0] == 1) return t; var v = t[1];` (Result).
struct Tries<'a, F: FnMut(&str) -> String> {
    kinds: &'a HashMap<Span, Option<usize>>,
    adts: &'a [Adt],
    fresh: &'a mut F,
    errors: &'a mut Vec<Error>,
}

impl<F: FnMut(&str) -> String> Tries<'_, F> {
    fn list(&mut self, stmts: &mut Vec<Stmt>) {
        let mut k = 0;
        while k < stmts.len() {
            let span = stmts[k].span;
            let slot: Option<&mut Expr> = match &mut stmts[k].kind {
                StmtKind::Var(d) => d.items.first_mut().and_then(|i| i.init.as_mut()),
                StmtKind::Return(r) => r.value.as_mut(),
                StmtKind::Expr(e) => match &mut e.kind {
                    ExprKind::Binary {
                        op: BinaryOp::Assign,
                        left,
                        right,
                        ..
                    } if matches!(left.kind, ExprKind::Ident(_)) => Some(&mut **right),
                    _ => Some(e),
                },
                _ => None,
            };
            let Some(slot) = slot else {
                k += 1;
                continue;
            };
            let Some(x) = tried(slot) else {
                k += 1;
                continue;
            };
            let Some(adt) = self.kinds.get(&x.span).copied().flatten() else {
                self.errors.push(Error::new(
                    "`?`: the type of this value is not known to be an Option or a Result \
                     (declare it)",
                    x.span,
                ));
                k += 1;
                continue;
            };
            let x = x.clone();
            let name = (self.fresh)(TRIED);
            let t = ident(&name, span);
            let nullable = self.adts[adt].nullable;
            *slot = if nullable {
                t.clone()
            } else {
                Expr {
                    kind: ExprKind::Index {
                        target: Box::new(t.clone()),
                        index: Box::new(int(1, span)),
                        optional: false,
                    },
                    span,
                }
            };
            let (test, early) = if nullable {
                (
                    Expr {
                        kind: ExprKind::Binary {
                            op: BinaryOp::Eq,
                            op_span: span,
                            left: Box::new(t.clone()),
                            right: Box::new(Expr {
                                kind: ExprKind::Null,
                                span,
                            }),
                        },
                        span,
                    },
                    Expr {
                        kind: ExprKind::Null,
                        span,
                    },
                )
            } else {
                (
                    Expr {
                        kind: ExprKind::Binary {
                            op: BinaryOp::Eq,
                            op_span: span,
                            left: Box::new(Expr {
                                kind: ExprKind::Index {
                                    target: Box::new(t.clone()),
                                    index: Box::new(int(0, span)),
                                    optional: false,
                                },
                                span,
                            }),
                            right: Box::new(int(1, span)),
                        },
                        span,
                    },
                    t.clone(),
                )
            };
            let declare = Stmt {
                kind: StmtKind::Var(VarDecl {
                    annotations: Vec::new(),
                    kind: DeclKind::Var(span),
                    items: vec![VarItem {
                        name: Ident { name, span },
                        init: Some(x),
                        span,
                    }],
                }),
                span,
            };
            let check = Stmt {
                kind: StmtKind::If(IfStmt {
                    cond: test,
                    then_body: Body::Block(Block {
                        statements: vec![Stmt {
                            kind: StmtKind::Return(ReturnStmt {
                                optional: false,
                                value: Some(early),
                            }),
                            span,
                        }],
                        span,
                    }),
                    else_branch: None,
                }),
                span,
            };
            stmts.splice(k..k, [declare, check]);
            k += 3;
        }
    }
}

impl<F: FnMut(&str) -> String> VisitMut for Tries<'_, F> {
    fn visit_block(&mut self, b: &mut Block) {
        self.list(&mut b.statements);
        walk_block(self, b);
    }

    fn visit_body(&mut self, b: &mut Body) {
        if let Body::Single(s) = b
            && let StmtKind::Var(_) | StmtKind::Expr(_) | StmtKind::Return(_) = &s.kind
        {
            let mut stmts = vec![(**s).clone()];
            self.list(&mut stmts);
            if stmts.len() > 1 {
                *b = Body::Block(Block {
                    span: stmts[0].span,
                    statements: stmts,
                });
            }
        }
        walk_body(self, b);
    }
}

/// A `?` left (not a whole statement value) is an error.
struct LeftTries<'a>(&'a mut Vec<Error>);

impl VisitMut for LeftTries<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let Some(x) = tried(e) {
            self.0.push(Error::new(
                "`?` ends a statement value: `var x = f()?`, `x = f()?`, `f()?`, `return f()?`",
                x.span,
            ));
        }
        walk_expr(self, e);
    }
}
