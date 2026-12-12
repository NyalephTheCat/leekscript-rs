//! v5 enums: their constants, the enum a value is known to belong to, the typing rule
//! (`ENUM_TYPE_MISMATCH`), `match` / `switch` exhaustiveness and the enum API
//! (`values`, `fromValue`, `fromName`, `nameOf`, `name`, `value`, `ordinal`).
//!
//! A constant *is* its value (an integer or a string): the static type of an enum value is its
//! base type, and the enum is carried beside it. It is known for constants `Color.X`,
//! variables, parameters, globals and returns declared `Color` / `Color?`, `fromValue` /
//! `fromName`, a `var` initialised by a constant and never assigned again, and `this` in the
//! enum's own methods ([`Analyzer::enum_of`]).

use std::collections::{HashMap, HashSet};

use leekscript_syntax::ast::{
    BinaryOp, ClassDecl, EnumConstant, Expr, ExprKind, MemberKind, NumberValue, PostfixOp,
    ReturnSpec, Stmt, TypeExpr, TypeKind, UnaryOp,
};
use leekscript_syntax::{ErrorCode, Span};

use super::Analyzer;
use crate::{Binding, ClassId, EnumInfo, EnumValue, FuncId, GlobalId, NodeId, Type, VarId};

/// The enums known for declarations.
#[derive(Debug, Default)]
pub(crate) struct EnumState {
    /// Variables and parameters declared with an enum type, or `var x = Color.X` never
    /// assigned again.
    pub(crate) vars: HashMap<VarId, ClassId>,
    /// Globals declared with an enum type.
    pub(crate) globals: HashMap<GlobalId, ClassId>,
    /// Functions and methods whose declared return type is an enum.
    pub(crate) returns: HashMap<FuncId, ClassId>,
    /// `var` declarations assigned somewhere after their declaration (by name, per program:
    /// an approximation that only costs a lost enum name).
    pub(crate) reassigned: HashSet<String>,
}

/// The value of a constant written as a literal: an integer (possibly negative or
/// parenthesised) or a string.
fn literal(e: &Expr) -> Option<EnumValue> {
    match &e.kind {
        ExprKind::Paren(inner) => literal(inner),
        ExprKind::Number(n) => match &n.value {
            NumberValue::Integer(i) => Some(EnumValue::Int(*i)),
            _ => None,
        },
        ExprKind::String(s) => Some(EnumValue::Str(s.value.clone())),
        _ => None,
    }
}

impl Analyzer<'_> {
    /// The enum a class name designates, if it is one.
    pub(crate) fn enum_class(&self, c: ClassId) -> Option<&EnumInfo> {
        self.out.classes.get(c).and_then(|k| k.enum_info.as_ref())
    }

    /// Registers the constants of an enum as its static final fields and reports invalid,
    /// mixed and duplicate values.
    pub(crate) fn register_enum(&mut self, c: &ClassDecl, id: ClassId, consts: &[EnumConstant]) {
        let mut info = EnumInfo::default();
        let mut strings: Option<bool> = None;
        let mut next = 0i64;
        for k in consts {
            let name = &k.name.name;
            if info.constants.iter().any(|(n, _)| n == name) {
                self.pre_err(
                    ErrorCode::FieldAlreadyExists,
                    k.name.span,
                    vec![name.clone()],
                );
                continue;
            }
            let value = match &k.value {
                None => {
                    if strings == Some(true) {
                        self.pre_err(ErrorCode::EnumMixedValues, k.name.span, vec![name.clone()]);
                        continue;
                    }
                    EnumValue::Int(next)
                }
                Some(e) => match literal(e) {
                    Some(v) => v,
                    None => {
                        self.pre_err(ErrorCode::EnumInvalidValue, e.span, vec![name.clone()]);
                        continue;
                    }
                },
            };
            let is_string = matches!(value, EnumValue::Str(_));
            match strings {
                None => strings = Some(is_string),
                Some(s) if s != is_string => {
                    self.pre_err(ErrorCode::EnumMixedValues, k.span, vec![name.clone()]);
                    continue;
                }
                _ => {}
            }
            if let EnumValue::Int(i) = value {
                next = i.wrapping_add(1);
            }
            if info.constants.iter().any(|(_, v)| *v == value) {
                self.pre_err(ErrorCode::EnumDuplicateValue, k.span, vec![name.clone()]);
                continue;
            }
            info.constants.push((name.clone(), value));
        }
        let base = info.base();
        for (name, _) in &info.constants {
            self.out.classes[id].static_fields.push(crate::FieldInfo {
                name: name.clone(),
                declared: Some(base.clone()),
                access: leekscript_syntax::ast::Access::Public,
                is_final: true,
                member: usize::MAX,
            });
        }
        // Fields and constructors are refused (methods only).
        for m in &c.members {
            match &m.kind {
                MemberKind::Field { name, .. } => {
                    self.pre_err(
                        ErrorCode::EnumRestricted,
                        name.span,
                        vec![c.name.name.clone()],
                    );
                }
                MemberKind::Constructor { .. } => {
                    self.pre_err(ErrorCode::EnumRestricted, m.span, vec![c.name.name.clone()]);
                }
                MemberKind::Method { .. } => {}
            }
        }
        self.out.classes[id].enum_info = Some(info);
    }

    /// The enum a type expression names (`Color` or `Color?`).
    pub(crate) fn enum_of_type(&self, t: Option<&TypeExpr>) -> Option<ClassId> {
        if !self.v5() {
            return None;
        }
        let t = t?;
        match &t.kind {
            TypeKind::Named(n) => {
                let c = *self.out.class_names.get(n)?;
                self.enum_class(c).map(|_| c)
            }
            TypeKind::Nullable(inner) => self.enum_of_type(Some(inner)),
            _ => None,
        }
    }

    /// The enum of a declared return.
    pub(crate) fn enum_of_return(&self, r: Option<&ReturnSpec>) -> Option<ClassId> {
        match r {
            Some(ReturnSpec::Type(t)) => self.enum_of_type(Some(t)),
            _ => None,
        }
    }

    /// Records the enum of a declared variable or parameter.
    pub(crate) fn tag_var(&mut self, v: VarId, ty: Option<&TypeExpr>) {
        if let Some(c) = self.enum_of_type(ty) {
            self.enums.vars.insert(v, c);
        }
    }

    /// The enum `e`'s value is known to belong to.
    pub(crate) fn enum_of(&self, e: &Expr) -> Option<ClassId> {
        if !self.v5() || self.out.classes.iter().all(|c| c.enum_info.is_none()) {
            return None;
        }
        match &e.kind {
            ExprKind::Paren(inner) => self.enum_of(inner),
            ExprKind::Ident(_) | ExprKind::This => match self.out.bindings.get(&NodeId::of(e))? {
                Binding::Local(v) => self.enums.vars.get(v).copied(),
                Binding::Global(g) => self.enums.globals.get(g).copied(),
                Binding::StaticField(c, n) => {
                    self.enum_class(*c).and_then(|i| i.value(n)).map(|_| *c)
                }
                Binding::This => {
                    let c = self.class_ctx?.class;
                    self.enum_class(c).map(|_| c)
                }
                _ => None,
            },
            ExprKind::Member { object, name, .. } => {
                let c = self.enum_class_value(object)?;
                self.enum_class(c)?.value(&name.name).map(|_| c)
            }
            ExprKind::Call { callee, .. } => match &callee.kind {
                ExprKind::Ident(_) => match self.out.bindings.get(&NodeId::of(&**callee))? {
                    Binding::Function(f) => self.enums.returns.get(f).copied(),
                    Binding::Method(c, n) | Binding::StaticMethod(c, n) => self
                        .method_info(*c, n, false)
                        .into_iter()
                        .chain(self.method_info(*c, n, true))
                        .find_map(|(_, m)| self.enums.returns.get(&m.func).copied()),
                    _ => None,
                },
                ExprKind::Member { object, name, .. } => {
                    if let Some(c) = self.enum_class_value(object) {
                        if matches!(name.name.as_str(), "fromValue" | "fromName")
                            && self.method_info(c, &name.name, true).is_empty()
                        {
                            return Some(c);
                        }
                        return self
                            .method_info(c, &name.name, true)
                            .into_iter()
                            .find_map(|(_, m)| self.enums.returns.get(&m.func).copied());
                    }
                    let c = self.enum_of(object)?;
                    self.method_info(c, &name.name, false)
                        .into_iter()
                        .find_map(|(_, m)| self.enums.returns.get(&m.func).copied())
                }
                _ => None,
            },
            ExprKind::Ternary {
                then, otherwise, ..
            } => {
                let a = self.enum_of(then)?;
                (self.enum_of(otherwise) == Some(a)).then_some(a)
            }
            ExprKind::Binary {
                op: BinaryOp::Coalesce,
                left,
                right,
                ..
            } => {
                let a = self.enum_of(left)?;
                (self.enum_of(right) == Some(a)).then_some(a)
            }
            _ => None,
        }
    }

    /// The enum an expression names as a class value (`Color` in `Color.RED`).
    pub(crate) fn enum_class_value(&self, e: &Expr) -> Option<ClassId> {
        let ExprKind::Ident(_) = &e.kind else {
            return None;
        };
        match self.out.bindings.get(&NodeId::of(e))? {
            Binding::Class(c) => self.enum_class(*c).map(|_| *c),
            _ => None,
        }
    }

    /// `ENUM_TYPE_MISMATCH` (an error in strict mode) when a value is stored into a target of
    /// another enum, or mixes an enum with its base type. `target`: the target's enum;
    /// `declared`: its declared type (`None`: untyped, never checked).
    pub(crate) fn check_enum_store(
        &mut self,
        target: Option<ClassId>,
        declared: Option<&Type>,
        value: &Expr,
        value_t: &Type,
    ) {
        if !self.v5() {
            return;
        }
        let source = self.enum_of(value);
        let mismatch = match (target, source) {
            (Some(t), Some(s)) => t != s,
            (Some(t), None) => {
                let base = self.enum_class(t).map(EnumInfo::base);
                base.is_some_and(|b| value_t.without_null() == b)
            }
            (None, Some(_)) => declared.is_some_and(|d| {
                let d = d.without_null();
                matches!(d, Type::Int | Type::Str | Type::Real)
            }),
            (None, None) => false,
        };
        if mismatch {
            let name = |c: Option<ClassId>, t: &Type, a: &Self| match c {
                Some(c) => a.out.classes[c].name.clone(),
                None => a.ty(t),
            };
            let params = vec![
                name(source, value_t, self),
                name(target, declared.unwrap_or(&Type::Any), self),
            ];
            self.diag(self.strict, ErrorCode::EnumTypeMismatch, value.span, params);
        }
    }

    /// `c += x`, `c++` … on an enum-typed variable.
    pub(crate) fn check_enum_update(&mut self, target: &Expr, span: Span) {
        if !self.v5() {
            return;
        }
        if let Some(c) = self.enum_of(target) {
            // `var c = Color.X` reassigned is untyped: only declared targets count.
            let declared = match self.out.bindings.get(&NodeId::of(target)) {
                Some(Binding::Local(v)) => self.out.vars[*v].declared.is_some(),
                Some(Binding::Global(g)) => self.out.globals[*g].declared.is_some(),
                _ => false,
            };
            if declared {
                let name = self.out.classes[c].name.clone();
                self.diag(
                    self.strict,
                    ErrorCode::EnumTypeMismatch,
                    span,
                    vec![
                        self.ty(&self.enum_class(c).map_or(Type::Int, EnumInfo::base)),
                        name,
                    ],
                );
            }
        }
    }

    /// `ENUM_NOT_EXHAUSTIVE`: a `match` / `switch` without default over an enum value that
    /// forgets constants (named in the warning).
    pub(crate) fn check_exhaustive(&mut self, subject: &Expr, cases: &[&Expr], span: Span) {
        let Some(c) = self.enum_of(subject) else {
            return;
        };
        let Some(info) = self.enum_class(c) else {
            return;
        };
        let mut covered: Vec<EnumValue> = Vec::new();
        for e in cases {
            if self.enum_of(e) == Some(c)
                && let ExprKind::Member { name, .. } = &strip(e).kind
                && let Some(v) = info.value(&name.name)
            {
                covered.push(v.clone());
            } else if let ExprKind::Ident(n) = &strip(e).kind
                && let Some(v) = info.value(n)
            {
                covered.push(v.clone());
            }
        }
        let missing: Vec<String> = info
            .constants
            .iter()
            .filter(|(_, v)| !covered.contains(v))
            .map(|(n, _)| n.clone())
            .collect();
        if !missing.is_empty() {
            let name = self.out.classes[c].name.clone();
            self.warn(
                ErrorCode::EnumNotExhaustive,
                span,
                vec![name, missing.join(", ")],
            );
        }
    }

    /// `Color.values()`, `fromValue(v)`, `fromName(s)`, `nameOf(x)` (unless the enum declares
    /// a static method of that name): the result type, `None` for another member.
    pub(crate) fn enum_static_call(
        &mut self,
        c: ClassId,
        name: &str,
        n: usize,
        span: Span,
    ) -> Option<Type> {
        let info = self.enum_class(c)?;
        if !self.method_info(c, name, true).is_empty() {
            return None;
        }
        let base = info.base();
        let (arity, t) = match name {
            "values" => (0, Type::Array(Box::new(base))),
            "fromValue" | "fromName" => (1, base.nullable()),
            "nameOf" => (1, Type::Str.nullable()),
            _ => return None,
        };
        if n != arity {
            self.err(ErrorCode::InvalidParameterCount, span, vec![]);
            return Some(Type::Any);
        }
        Some(t)
    }

    /// `c.name()`, `c.value()`, `c.ordinal()` and the enum's own methods on a value of a known
    /// enum: the result type, `None` when the name is none of them.
    pub(crate) fn enum_instance_call(
        &mut self,
        c: ClassId,
        name: &str,
        n: usize,
        span: Span,
    ) -> Option<Type> {
        let info = self.enum_class(c)?;
        let base = info.base();
        let ms = self.method_info(c, name, false);
        if !ms.is_empty() {
            if let Some((_, m)) = ms.iter().find(|(_, m)| m.min <= n && n <= m.max) {
                return Some(self.out.funcs[m.func].ret.clone());
            }
            self.err(ErrorCode::InvalidParameterCount, span, vec![]);
            return Some(Type::Any);
        }
        let t = match name {
            "name" => Type::Str,
            "value" => base,
            "ordinal" => Type::Int,
            _ => return None,
        };
        if n != 0 {
            self.err(ErrorCode::InvalidParameterCount, span, vec![]);
            return Some(Type::Any);
        }
        Some(t)
    }

    /// Collects the names of `var` declarations assigned after their declaration.
    pub(crate) fn collect_reassigned(&mut self, stmts: &[Stmt]) {
        let mut names = HashSet::new();
        super::visit_stmts(stmts, &mut |e, _| match &e.kind {
            ExprKind::Binary { op, left, .. } if op.is_assignment() => {
                if let ExprKind::Ident(n) = &left.kind {
                    names.insert(n.clone());
                }
            }
            ExprKind::Postfix {
                op: PostfixOp::Inc | PostfixOp::Dec,
                operand,
                ..
            } => {
                if let ExprKind::Ident(n) = &operand.kind {
                    names.insert(n.clone());
                }
            }
            ExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec,
                operand,
                ..
            } => {
                if let ExprKind::Ident(n) = &operand.kind {
                    names.insert(n.clone());
                }
            }
            _ => {}
        });
        self.enums.reassigned = names;
    }
}

fn strip(mut e: &Expr) -> &Expr {
    while let ExprKind::Paren(inner) = &e.kind {
        e = inner;
    }
    e
}
