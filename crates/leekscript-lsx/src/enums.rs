//! v5 enums lowered for a LeekScript 4 output.
//!
//! In LeekScript 5 an enum constant *is* its value, an integer or a string, and reading
//! `Color.RED` costs nothing (checked on the Java generator, 2026-12-15). LeekScript 4 has no
//! `enum`: each one becomes a class of `static final` tables (one operation to initialise at
//! any size) with the API as static methods, and
//! - `Color.RED` (and the implicit `RED` inside the enum) becomes its literal (still free);
//! - `c.name()`, `c.ordinal()`, `c.value()` and the enum's own methods on a value the analysis
//!   knows to be of the enum become `Color.nameOf(c)`, `Color.__lsxOrd(c)`, `c` and
//!   `Color.m(c, …)`: instance methods become static ones taking the value first;
//! - `x instanceof Color` becomes `Color.__lsxIs(x)`;
//! - the type `Color` becomes the base type (`integer` or `string`).
//!
//! One difference: LeekScript 5 raises `ENUM_UNKNOWN_VALUE` for `c.name()` (or a method) on a
//! value that is none of the constants; the lowered call gives null (the method runs).

use std::collections::HashMap;

use leekscript_analysis::{Analysis, Binding, ClassId, EnumInfo, EnumValue, NodeId};
use leekscript_syntax::Program;
use leekscript_syntax::Span;
use leekscript_syntax::ast::*;

use crate::compile::Error;
use crate::visit::{VisitMut, walk_expr, walk_member, walk_param, walk_program, walk_stmt};

/// The parameter standing for the value in an enum's methods.
const SELF: &str = "__lsxSelf";
const VALUES: &str = "__lsxV";
const NAMES: &str = "__lsxN";
const ORDINALS: &str = "__lsxO";
const BY_NAME: &str = "__lsxB";
const ORDINAL: &str = "__lsxOrd";
const IS: &str = "__lsxIs";

/// Most constants of a `@flags` enum (bits of a 64-bit integer, sign excluded).
pub const MAX_FLAGS: usize = 63;

/// lsx enum features, before the analysis:
/// - `@flags enum Perm { R, W, X }`: each constant without a value gets the next bit (`1`,
///   `2`, `4`, …), to combine with `|` and test with `&`; constants with a value (`RW = 3`)
///   keep it.
/// - A `match` whose patterns are all constants of one enum (`Dir.N`), without `_`, must
///   cover every constant (except for `@flags` enums): otherwise it is an error naming the
///   missing ones.
pub fn front(program: &mut Program) -> Vec<Error> {
    let mut errors = Vec::new();
    let mut constants: HashMap<String, Vec<String>> = HashMap::new();
    for s in &mut program.statements {
        let StmtKind::Class(c) = &mut s.kind else {
            continue;
        };
        let flags = c.annotations.iter().any(|a| a.name.name == "flags");
        let Some(list) = &mut c.enum_constants else {
            if flags {
                errors.push(Error::new("@flags applies to an enum", c.name.span));
            }
            continue;
        };
        if flags {
            for (bit, k) in list.iter_mut().filter(|k| k.value.is_none()).enumerate() {
                if bit >= MAX_FLAGS {
                    errors.push(Error::new(
                        format!("@flags enum {}: more than {MAX_FLAGS} bits", c.name.name),
                        k.span,
                    ));
                    break;
                }
                k.value = Some(int(1i64 << bit));
            }
        } else {
            constants.insert(
                c.name.name.clone(),
                list.iter().map(|k| k.name.name.clone()).collect(),
            );
        }
    }
    if !constants.is_empty() {
        // A bare constant as a match pattern (`A -> …`): the enum's, when one enum has it and
        // nothing else is named so.
        let mut declared = std::collections::HashSet::new();
        crate::adts::collect_declared(program, &mut declared);
        let mut owner: HashMap<String, Option<String>> = HashMap::new();
        for (c, ks) in &constants {
            for k in ks {
                owner
                    .entry(k.clone())
                    .and_modify(|o| *o = None)
                    .or_insert_with(|| Some(c.clone()));
            }
        }
        let bare: HashMap<String, String> = owner
            .into_iter()
            .filter(|(k, _)| !declared.contains(k))
            .filter_map(|(k, c)| Some((k, c?)))
            .collect();
        walk_program(&mut Patterns(&bare), program);
        let mut check = Exhaustive {
            constants: &constants,
            errors: &mut errors,
        };
        walk_program(&mut check, program);
    }
    errors
}

/// Qualifies bare enum constants in match patterns.
struct Patterns<'a>(&'a HashMap<String, String>);

impl VisitMut for Patterns<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Match(m) = &mut e.kind {
            for p in m
                .arms
                .iter_mut()
                .flat_map(|a| a.patterns.iter_mut().flatten())
            {
                if let ExprKind::Ident(n) = &p.kind
                    && let Some(c) = self.0.get(n)
                {
                    let span = p.span;
                    p.kind = ExprKind::Member {
                        object: Box::new(Expr {
                            kind: ExprKind::Ident(c.clone()),
                            span,
                        }),
                        name: Ident {
                            name: n.clone(),
                            span,
                        },
                        optional: false,
                    };
                }
            }
        }
        walk_expr(self, e);
    }
}

struct Exhaustive<'a> {
    constants: &'a HashMap<String, Vec<String>>,
    errors: &'a mut Vec<Error>,
}

impl VisitMut for Exhaustive<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Match(m) = &e.kind
            && m.arms.iter().all(|a| a.patterns.is_some())
        {
            let mut owner: Option<&str> = None;
            let mut covered: Vec<&str> = Vec::new();
            let mut all = true;
            for p in m.arms.iter().flat_map(|a| a.patterns.iter().flatten()) {
                match &p.kind {
                    ExprKind::Member { object, name, .. }
                        if matches!(&object.kind, ExprKind::Ident(c)
                            if self.constants.contains_key(c)
                                && owner.is_none_or(|o| o == c)) =>
                    {
                        let ExprKind::Ident(c) = &object.kind else {
                            unreachable!()
                        };
                        owner = Some(c);
                        covered.push(&name.name);
                    }
                    _ => all = false,
                }
            }
            if all && let Some(c) = owner {
                let missing: Vec<&str> = self.constants[c]
                    .iter()
                    .map(String::as_str)
                    .filter(|k| !covered.contains(k))
                    .collect();
                if !missing.is_empty() {
                    self.errors.push(Error::new(
                        format!(
                            "match on {c} misses {} (add them, or `_`)",
                            missing.join(", ")
                        ),
                        e.span,
                    ));
                }
            }
        }
        walk_expr(self, e);
    }
}

/// Lowers the enums of `program` (analysed as LeekScript 5 in `a`).
pub fn to_v4(program: &mut Program, a: &Analysis) -> Vec<Error> {
    let enums: HashMap<ClassId, &EnumInfo> = a
        .classes
        .iter()
        .enumerate()
        .filter_map(|(id, c)| Some((id as ClassId, c.enum_info.as_ref()?)))
        .collect();
    if enums.is_empty() {
        return Vec::new();
    }
    let names = a
        .class_names
        .iter()
        .filter(|(_, id)| enums.contains_key(id))
        .map(|(n, id)| (n.clone(), *id))
        .collect();
    let mut l = Lowering {
        a,
        enums: &enums,
        names,
        current: None,
        errors: Vec::new(),
    };
    walk_program(&mut l, program);
    l.errors
}

struct Lowering<'a> {
    a: &'a Analysis,
    enums: &'a HashMap<ClassId, &'a EnumInfo>,
    names: HashMap<String, ClassId>,
    /// The enum whose instance method is being lowered.
    current: Option<ClassId>,
    errors: Vec<Error>,
}

impl Lowering<'_> {
    fn enum_name(&self, c: ClassId) -> String {
        self.a.classes[c].name.clone()
    }

    fn base(&self, c: ClassId) -> &'static str {
        if self.enums[&c].is_string() {
            "string"
        } else {
            "integer"
        }
    }

    /// The enum a class reference designates.
    fn enum_ref(&self, e: &Expr) -> Option<ClassId> {
        match self.a.bindings.get(&NodeId::of(e)) {
            Some(Binding::Class(c)) if self.enums.contains_key(c) => Some(*c),
            _ => None,
        }
    }

    fn has_method(&self, c: ClassId, name: &str) -> bool {
        self.a.classes[c].methods.iter().any(|m| m.name == name)
    }

    fn has_static_method(&self, c: ClassId, name: &str) -> bool {
        self.a.classes[c]
            .static_methods
            .iter()
            .any(|m| m.name == name)
    }

    fn rewrite_type(&self, t: &mut TypeExpr) {
        match &mut t.kind {
            TypeKind::Named(n) => {
                if let Some(c) = self.names.get(n.as_str()) {
                    *n = self.base(*c).into();
                }
            }
            TypeKind::Array(Some(x)) | TypeKind::Set(Some(x)) | TypeKind::Nullable(x) => {
                self.rewrite_type(x)
            }
            TypeKind::Map(Some((k, v))) => {
                self.rewrite_type(k);
                self.rewrite_type(v);
            }
            TypeKind::Function { params, ret, .. } => {
                for p in params {
                    self.rewrite_type(p);
                }
                if let Some(r) = ret {
                    self.rewrite_type(r);
                }
            }
            TypeKind::Union(list) => {
                for x in list {
                    self.rewrite_type(x);
                }
            }
            TypeKind::Generic { args, .. } => {
                for x in args {
                    self.rewrite_type(x);
                }
            }
            _ => {}
        }
    }

    /// The tables and the API of an enum, as static members.
    fn api(&self, c: ClassId) -> Vec<ClassMember> {
        let info = self.enums[&c];
        let k = || id(&self.enum_name(c));
        let value = |v: &EnumValue| match v {
            EnumValue::Int(i) => int(*i),
            EnumValue::Str(s) => string(s),
        };
        let mut out = vec![
            static_final(
                VALUES,
                ExprKind::Array(info.constants.iter().map(|(_, v)| value(v)).collect()),
            ),
            static_final(
                NAMES,
                map(info
                    .constants
                    .iter()
                    .map(|(n, v)| (value(v), string(n)))
                    .collect()),
            ),
            static_final(
                ORDINALS,
                map(info
                    .constants
                    .iter()
                    .enumerate()
                    .map(|(i, (_, v))| (value(v), int(i as i64)))
                    .collect()),
            ),
            static_final(
                BY_NAME,
                map(info
                    .constants
                    .iter()
                    .map(|(n, v)| (string(n), value(v)))
                    .collect()),
            ),
        ];
        let v = || id("v");
        let api: [(&str, Expr); 6] = [
            ("values", call(id("clone"), vec![member(k(), VALUES)])),
            (
                "fromValue",
                ternary(
                    call(id("mapContainsKey"), vec![member(k(), ORDINALS), v()]),
                    v(),
                    expr(ExprKind::Null),
                ),
            ),
            ("fromName", index(member(k(), BY_NAME), v())),
            ("nameOf", index(member(k(), NAMES), v())),
            (ORDINAL, index(member(k(), ORDINALS), v())),
            (
                IS,
                call(id("mapContainsKey"), vec![member(k(), ORDINALS), v()]),
            ),
        ];
        for (name, body) in api {
            let params = if name == "values" {
                Vec::new()
            } else {
                vec![param("v", None)]
            };
            if !self.has_static_method(c, name) {
                out.push(static_method(name, params, None, ret_block(body)));
            }
        }
        out
    }
}

impl VisitMut for Lowering<'_> {
    fn visit_type(&mut self, t: &mut TypeExpr) {
        self.rewrite_type(t);
    }

    fn visit_param(&mut self, p: &mut Param) {
        if let Some(t) = &mut p.ty {
            self.rewrite_type(t);
        }
        walk_param(self, p);
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Class(c) = &mut s.kind
            && c.enum_constants.is_some()
            && let Some(&id) = self.a.class_names.get(&c.name.name)
            && self.enums.contains_key(&id)
        {
            let base = self.base(id);
            for m in &mut c.members {
                let instance = m.static_span.is_none();
                self.current = instance.then_some(id);
                self.visit_member(m);
                self.current = None;
                if instance && let MemberKind::Method { params, .. } = &mut m.kind {
                    // The value comes first.
                    params.insert(0, param(SELF, Some(named(base))));
                    m.static_span = Some(Span::default());
                }
            }
            c.enum_constants = None;
            let mut members = self.api(id);
            members.append(&mut c.members);
            c.members = members;
            return;
        }
        walk_stmt(self, s);
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        if let MemberKind::Field { ty: Some(t), .. } | MemberKind::Method { ret: Some(t), .. } =
            &mut m.kind
        {
            self.rewrite_type(t);
        }
        walk_member(self, m);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        // Decided before the children change (keys are node addresses, which stay).
        let key = NodeId::of(&*e);
        match &e.kind {
            ExprKind::Member { object, name, .. } => {
                if let Some(c) = self.enum_ref(object)
                    && let Some(v) = self.enums[&c].value(&name.name)
                {
                    *e = literal(v);
                    return;
                }
            }
            ExprKind::Ident(n) => {
                if let Some(Binding::StaticField(c, _)) = self.a.bindings.get(&key)
                    && let Some(info) = self.enums.get(c)
                    && let Some(v) = info.value(n)
                {
                    *e = literal(v);
                    return;
                }
            }
            ExprKind::This if self.current.is_some() => {
                e.kind = ExprKind::Ident(SELF.into());
                return;
            }
            _ => {}
        }
        // Calls on values: receivers are looked up before the walk.
        let plan = match &e.kind {
            ExprKind::Call { callee, .. } => match &callee.kind {
                ExprKind::Member { object, name, .. } => self
                    .a
                    .enum_exprs
                    .get(&NodeId::of(&**object))
                    .map(|c| (*c, name.name.clone(), true)),
                ExprKind::Ident(n) => match self.a.bindings.get(&NodeId::of(&**callee)) {
                    Some(Binding::Method(c, _)) if self.enums.contains_key(c) => {
                        Some((*c, n.clone(), false))
                    }
                    _ => None,
                },
                _ => None,
            },
            ExprKind::Binary {
                op: BinaryOp::Instanceof,
                right,
                ..
            } => self.enum_ref(right).map(|c| (c, String::new(), false)),
            _ => None,
        };
        walk_expr(self, e);
        let Some((c, name, explicit)) = plan else {
            return;
        };
        let k = id(&self.enum_name(c));
        let span = e.span;
        match std::mem::replace(&mut e.kind, ExprKind::Null) {
            ExprKind::Binary { left, .. } => {
                e.kind = call(member(k, IS), vec![*left]).kind;
            }
            ExprKind::Call { callee, mut args } => {
                let receiver = match callee.kind {
                    ExprKind::Member { object, .. } if explicit => *object,
                    _ => id(SELF),
                };
                let user = self.has_method(c, &name);
                e.kind = match name.as_str() {
                    "name" if !user => call(member(k, "nameOf"), vec![receiver]).kind,
                    "ordinal" if !user => call(member(k, ORDINAL), vec![receiver]).kind,
                    "value" if !user => ExprKind::Paren(Box::new(receiver)),
                    _ => {
                        args.insert(0, receiver);
                        call(member(k, &name), args).kind
                    }
                };
            }
            other => {
                self.errors
                    .push(Error::new("enum rewrite on an unexpected node", span));
                e.kind = other;
            }
        }
    }
}

// -- builders ----------------------------------------------------------------------------------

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

fn named(name: &str) -> TypeExpr {
    TypeExpr {
        kind: TypeKind::Named(name.into()),
        span: Span::default(),
    }
}

fn int(i: i64) -> Expr {
    expr(ExprKind::Number(NumberLit {
        raw: i.unsigned_abs().to_string(),
        negative: i < 0,
        value: NumberValue::Integer(i),
    }))
}

/// A single-quoted string literal (double quotes when it holds a `'`; enum values and names
/// come from literals and identifiers).
fn string(s: &str) -> Expr {
    let q = if s.contains('\'') { '"' } else { '\'' };
    let mut raw = String::from(q);
    for c in s.chars() {
        match c {
            '\\' => raw.push_str("\\\\"),
            '"' if q == '"' => raw.push_str("\\\""),
            '\n' => raw.push_str("\\n"),
            '\t' => raw.push_str("\\t"),
            c => raw.push(c),
        }
    }
    raw.push(q);
    expr(ExprKind::String(StringLit {
        raw,
        value: s.into(),
    }))
}

fn literal(v: &EnumValue) -> Expr {
    match v {
        EnumValue::Int(i) => int(*i),
        EnumValue::Str(s) => string(s),
    }
}

fn map(entries: Vec<(Expr, Expr)>) -> ExprKind {
    ExprKind::Map(
        entries
            .into_iter()
            .map(|(key, value)| MapEntry { key, value })
            .collect(),
    )
}

fn member(object: Expr, name: &str) -> Expr {
    expr(ExprKind::Member {
        object: Box::new(object),
        name: ident(name),
        optional: false,
    })
}

fn call(callee: Expr, args: Vec<Expr>) -> Expr {
    expr(ExprKind::Call {
        callee: Box::new(callee),
        args,
    })
}

fn index(object: Expr, key: Expr) -> Expr {
    expr(ExprKind::Index {
        target: Box::new(object),
        index: Box::new(key),
        optional: false,
    })
}

fn ternary(cond: Expr, then: Expr, otherwise: Expr) -> Expr {
    expr(ExprKind::Ternary {
        cond: Box::new(cond),
        then: Box::new(then),
        otherwise: Box::new(otherwise),
    })
}

fn param(name: &str, ty: Option<TypeExpr>) -> Param {
    Param {
        ty,
        reference: None,
        name: ident(name),
        default: None,
        span: Span::default(),
    }
}

fn ret_block(value: Expr) -> Block {
    Block {
        statements: vec![Stmt {
            kind: StmtKind::Return(ReturnStmt {
                optional: false,
                value: Some(value),
            }),
            span: Span::default(),
        }],
        span: Span::default(),
    }
}

fn static_final(name: &str, value: ExprKind) -> ClassMember {
    ClassMember {
        annotations: Vec::new(),
        access: None,
        static_span: Some(Span::default()),
        final_span: Some(Span::default()),
        kind: MemberKind::Field {
            ty: None,
            name: ident(name),
            init: Some(expr(value)),
        },
        span: Span::default(),
    }
}

fn static_method(
    name: &str,
    params: Vec<Param>,
    ret: Option<TypeExpr>,
    body: Block,
) -> ClassMember {
    ClassMember {
        annotations: Vec::new(),
        access: None,
        static_span: Some(Span::default()),
        final_span: None,
        kind: MemberKind::Method {
            ret,
            name: ident(name),
            params,
            guard: None,
            body,
        },
        span: Span::default(),
    }
}
