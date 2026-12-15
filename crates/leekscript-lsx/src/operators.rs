//! Operator overloading: `@operator("+") Vec plus(Vec o)` in a class makes `a + b` call it when
//! `a` is statically an instance of the class (or of a subclass).
//!
//! The operators: `+ - * / \ % ** < <= > >= == != & | ^ << >>` with one parameter, unary `-`
//! with none (`@operator("-")` with none is the negation). `a + b` becomes `a.plus(b)`;
//! `a += b` (a variable `a`) becomes `a = a.plus(b)`. The static type comes from the analysis,
//! and for an untyped local from what it is given: every value (initialiser, assignments) of
//! one class. A value whose class is not known (an untyped parameter, an array element) keeps
//! the LeekScript operator. Overloaded `==` also answers `x == null`: the method must handle it.

use std::collections::HashMap;

use leekscript_analysis::{Analysis, Binding, ClassId, NodeId, Type, VarId, analyze_program};
use leekscript_syntax::ast::*;

use crate::compile::Error;
use crate::visit::*;

/// Rounds of analysis and rewriting (`a + b + c` rewrites its inner sum first).
const ROUNDS: usize = 8;

fn binary(op: &str) -> Option<BinaryOp> {
    use BinaryOp::*;
    Some(match op {
        "+" => Add,
        "-" => Sub,
        "*" => Mul,
        "/" => Div,
        "\\" => IntDiv,
        "%" => Mod,
        "**" => Pow,
        "<" => Lt,
        "<=" => Le,
        ">" => Gt,
        ">=" => Ge,
        "==" => Eq,
        "!=" => Ne,
        "&" => BitAnd,
        "|" => BitOr,
        "^" => BitXor,
        "<<" => Shl,
        ">>" => Shr,
        _ => return None,
    })
}

/// The operator a compound assignment applies.
fn compound(op: BinaryOp) -> Option<BinaryOp> {
    use BinaryOp::*;
    Some(match op {
        AddAssign => Add,
        SubAssign => Sub,
        MulAssign => Mul,
        DivAssign => Div,
        IntDivAssign => IntDiv,
        ModAssign => Mod,
        PowAssign => Pow,
        ShlAssign => Shl,
        _ => return None,
    })
}

/// What the operators of a class call.
#[derive(Default, Clone)]
pub(crate) struct Operators {
    binary: Vec<(BinaryOp, String)>,
    negate: Option<String>,
}

/// Rewrites the overloaded operators of `program` (spans in `source`).
pub fn run(program: &mut Program, source: &str) -> Vec<Error> {
    let (by_class, mut errors) = table(program);
    if by_class.is_empty() || !errors.is_empty() {
        return errors;
    }
    for _ in 0..ROUNDS {
        let a = analyze_program(program, source, 5, false);
        let locals = infer_locals(program, &a, &by_class);
        let mut plan = Plan {
            classes: Classes {
                a: &a,
                locals: &locals,
                operators: &by_class,
            },
            rewrites: HashMap::new(),
            errors: &mut errors,
        };
        walk_program(&mut plan, program);
        if plan.rewrites.is_empty() {
            break;
        }
        let rewrites = plan.rewrites;
        walk_program(&mut Apply { rewrites }, program);
    }
    errors
}

/// The operators of each class of `program`, and the errors of their declarations.
pub(crate) fn table(program: &Program) -> (HashMap<String, Operators>, Vec<Error>) {
    let mut errors = Vec::new();
    let mut by_class: HashMap<String, Operators> = HashMap::new();
    for s in &program.statements {
        let StmtKind::Class(c) = &s.kind else {
            continue;
        };
        for m in &c.members {
            let Some(a) = m.annotations.iter().find(|a| a.name.name == "operator") else {
                continue;
            };
            let MemberKind::Method { name, params, .. } = &m.kind else {
                errors.push(Error::new("@operator applies to a method", a.span));
                continue;
            };
            if m.static_span.is_some() {
                errors.push(Error::new(
                    "@operator applies to an instance method",
                    a.span,
                ));
                continue;
            }
            let op = match a.args.as_slice() {
                [AnnotationArg { name: None, value }] => match &value.kind {
                    ExprKind::String(s) => s.value.clone(),
                    _ => String::new(),
                },
                _ => String::new(),
            };
            let ops = by_class.entry(c.name.name.clone()).or_default();
            match (binary(&op), params.len()) {
                (Some(BinaryOp::Sub), 0) => ops.negate = Some(name.name.clone()),
                (Some(b), 1) => ops.binary.push((b, name.name.clone())),
                (Some(_), _) => errors.push(Error::new(
                    format!(
                        "@operator(\"{op}\") {}: one parameter (none for a negation)",
                        name.name
                    ),
                    a.span,
                )),
                (None, _) => errors.push(Error::new(
                    format!("@operator: unknown operator \"{op}\""),
                    a.span,
                )),
            }
        }
    }
    (by_class, errors)
}

/// The static types of values, beyond the analysis's.
pub(crate) struct Classes<'a> {
    pub(crate) a: &'a Analysis,
    /// Untyped locals only ever given values of one type.
    pub(crate) locals: &'a HashMap<VarId, Type>,
    /// The overloaded operators.
    pub(crate) operators: &'a HashMap<String, Operators>,
}

/// Whether `t` says something (no `any` in it).
fn informative(t: &Type) -> bool {
    match t {
        Type::Any | Type::Empty | Type::Error | Type::Warning | Type::Void | Type::Union(_) => {
            false
        }
        Type::Array(x) | Type::Set(x) | Type::Interval(x) => informative(x),
        Type::Map(k, v) => informative(k) && informative(v),
        _ => true,
    }
}

/// `T | null` (an array element, a nullable value) taken as `T`: a null value fails the same
/// with the method as with the operator.
fn non_null(t: &Type) -> &Type {
    match t {
        Type::Union(xs) => {
            let mut rest = xs.iter().filter(|x| **x != Type::Null);
            match (rest.next(), rest.next()) {
                (Some(x), None) => x,
                _ => t,
            }
        }
        _ => t,
    }
}

impl Classes<'_> {
    /// The type of `e`'s values: its static type, an inferred local's type, or the declared
    /// return type of a method (or an overloaded operator) applied to a value of known class.
    pub(crate) fn type_of(&self, e: &Expr) -> Option<Type> {
        if let Some(t) = self.a.types.get(&NodeId::of(e)).map(non_null)
            && informative(t)
        {
            return Some(t.clone());
        }
        match &e.kind {
            ExprKind::Paren(x) => self.type_of(x),
            ExprKind::Ident(_) => match self.a.bindings.get(&NodeId::of(e)) {
                Some(Binding::Local(v)) => self.locals.get(v).cloned(),
                _ => None,
            },
            ExprKind::Call { callee, .. } => {
                let ExprKind::Member { object, name, .. } = &callee.kind else {
                    return None;
                };
                self.method_ret(self.class_of(object)?, &name.name)
            }
            ExprKind::Member { object, name, .. } => {
                self.field_type(self.class_of(object)?, &name.name)
            }
            // Big-integer arithmetic on an inferred big integer.
            ExprKind::Binary {
                op:
                    op @ (BinaryOp::BitAnd
                    | BinaryOp::BitOr
                    | BinaryOp::BitXor
                    | BinaryOp::Shl
                    | BinaryOp::Shr
                    | BinaryOp::Add
                    | BinaryOp::Sub
                    | BinaryOp::Mul),
                left,
                right,
                ..
            } if self.class_of(left).is_none() => {
                let (l, r) = (self.type_of(left)?, self.type_of(right)?);
                let shift = matches!(op, BinaryOp::Shl | BinaryOp::Shr);
                match (l, r) {
                    (Type::Big, Type::Int | Type::Big) => Some(Type::Big),
                    (Type::Int, Type::Big) if !shift => Some(Type::Big),
                    _ => None,
                }
            }
            ExprKind::Unary {
                op: UnaryOp::BitNot,
                operand,
                ..
            } if self.type_of(operand) == Some(Type::Big) => Some(Type::Big),
            ExprKind::Binary { op, left, .. } if !op.is_assignment() => {
                let c = self.class_of(left)?;
                let m = self.operator(c, |o| {
                    o.binary
                        .iter()
                        .find(|(b, _)| b == op)
                        .map(|(_, m)| m.clone())
                })?;
                self.method_ret(c, &m)
            }
            ExprKind::Unary {
                op: UnaryOp::Neg,
                operand,
                ..
            } => {
                let c = self.class_of(operand)?;
                let m = self.operator(c, |o| o.negate.clone())?;
                self.method_ret(c, &m)
            }
            _ => None,
        }
    }

    /// The class of `e`'s values.
    pub(crate) fn class_of(&self, e: &Expr) -> Option<ClassId> {
        match self.type_of(e)? {
            Type::Instance(c) => Some(c),
            _ => None,
        }
    }

    /// The declared type of field `name` of class `c` (or a parent).
    fn field_type(&self, mut c: ClassId, name: &str) -> Option<Type> {
        loop {
            let info = self.a.classes.get(c)?;
            if let Some(f) = info.fields.iter().find(|f| f.name == name) {
                return f
                    .declared
                    .as_ref()
                    .map(non_null)
                    .filter(|t| informative(t))
                    .cloned();
            }
            c = info.parent?;
        }
    }

    /// The declared return type of method `name` of class `c` (or a parent).
    fn method_ret(&self, mut c: ClassId, name: &str) -> Option<Type> {
        loop {
            let info = self.a.classes.get(c)?;
            if let Some(m) = info.methods.iter().find(|m| m.name == name) {
                let f = self.a.funcs.get(m.func)?;
                let t = non_null(&f.ret);
                return (f.ret_declared && informative(t)).then(|| t.clone());
            }
            c = info.parent?;
        }
    }

    /// The method an operator of class `c` calls (the operators of `c`, or of its nearest
    /// parent having some).
    pub(crate) fn operator(
        &self,
        mut c: ClassId,
        pick: impl Fn(&Operators) -> Option<String>,
    ) -> Option<String> {
        loop {
            let info = self.a.classes.get(c)?;
            if let Some(o) = self.operators.get(&info.name) {
                return pick(o);
            }
            c = info.parent?;
        }
    }
}

/// The class of each untyped local's values (`None`: not one class).
struct Infer<'a> {
    classes: Classes<'a>,
    /// First round: the initialisers only.
    inits_only: bool,
    seen: HashMap<VarId, Option<Type>>,
}

impl Infer<'_> {
    fn write(&mut self, v: VarId, value: Option<&Expr>) {
        let t = value.and_then(|e| self.classes.type_of(e));
        self.write_type(v, t);
    }

    fn write_type(&mut self, v: VarId, t: Option<Type>) {
        let entry = self.seen.entry(v).or_insert_with(|| t.clone());
        if *entry != t {
            *entry = None;
        }
    }
}

impl VisitMut for Infer<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Var(d) = &s.kind
            && matches!(d.kind, DeclKind::Var(_))
        {
            for i in &d.items {
                if let Some(&v) = self.classes.a.decls.get(&NodeId::of(i)) {
                    self.write(v, i.init.as_ref());
                }
            }
        }
        // `for (var x in xs)` over instances: x is one (the analysis types it in strict
        // mode only).
        if let StmtKind::ForIn(f) = &s.kind
            && matches!(f.value.decl, ForDecl::Var(_))
            && let Some(&v) = self.classes.a.decls.get(&NodeId::of(&f.value))
        {
            let t = self
                .classes
                .type_of(&f.iterable)
                .and_then(|t| match t {
                    Type::Array(e) | Type::Set(e) | Type::Map(_, e) => Some(*e),
                    _ => None,
                })
                .filter(|t| matches!(t, Type::Instance(_)));
            self.write_type(v, t);
        }
        walk_stmt(self, s);
    }

    fn visit_param(&mut self, p: &mut Param) {
        if let Some(&v) = self.classes.a.decls.get(&NodeId::of(p)) {
            self.seen.insert(v, None);
        }
        walk_param(self, p);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Binary {
            op, left, right, ..
        } = &e.kind
            && !self.inits_only
            && op.is_assignment()
            && let Some(Binding::Local(v)) = self.classes.a.bindings.get(&NodeId::of(&**left))
        {
            // A compound assignment keeps the class (its operator is the class's).
            if *op == BinaryOp::Assign {
                self.write(*v, Some(right));
            }
        }
        if let ExprKind::Unary {
            op: UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::Ref,
            operand,
            ..
        }
        | ExprKind::Postfix { operand, .. } = &e.kind
            && let Some(Binding::Local(v)) = self.classes.a.bindings.get(&NodeId::of(&**operand))
        {
            self.seen.insert(*v, None);
        }
        walk_expr(self, e);
    }
}

/// The type of each untyped local only ever given values of one type (optimistic: the
/// initialisers' types, then the locals some write disagrees with removed until none does).
/// The contents of an array are its initialiser's: what is pushed into it later is not seen.
pub(crate) fn infer_locals(
    program: &mut Program,
    a: &Analysis,
    operators: &HashMap<String, Operators>,
) -> HashMap<VarId, Type> {
    let mut locals: HashMap<VarId, Type> = HashMap::new();
    let mut inits_only = true;
    for _ in 0..ROUNDS {
        let mut infer = Infer {
            classes: Classes {
                a,
                locals: &locals,
                operators,
            },
            inits_only,
            seen: HashMap::new(),
        };
        walk_program(&mut infer, program);
        let next: HashMap<VarId, Type> = infer
            .seen
            .into_iter()
            .filter_map(|(v, c)| Some((v, c?)))
            .collect();
        let stable = !inits_only && next == locals;
        locals = next;
        inits_only = false;
        if stable {
            break;
        }
    }
    locals
}

struct Plan<'a> {
    classes: Classes<'a>,
    /// Node → method to call.
    rewrites: HashMap<NodeId, String>,
    errors: &'a mut Vec<Error>,
}

impl VisitMut for Plan<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        let method = match &e.kind {
            ExprKind::Binary { op, left, .. } => {
                let (op, assign) = match compound(*op) {
                    Some(o) => (o, true),
                    None => (*op, false),
                };
                let m = self.classes.class_of(left).and_then(|c| {
                    self.classes.operator(c, |o| {
                        o.binary
                            .iter()
                            .find(|(b, _)| *b == op)
                            .map(|(_, m)| m.clone())
                    })
                });
                if m.is_some() && assign && !matches!(left.kind, ExprKind::Ident(_)) {
                    self.errors.push(Error::new(
                        "an overloaded compound assignment needs a variable on the left",
                        e.span,
                    ));
                    return;
                }
                m
            }
            ExprKind::Unary {
                op: UnaryOp::Neg,
                operand,
                ..
            } => self
                .classes
                .class_of(operand)
                .and_then(|c| self.classes.operator(c, |o| o.negate.clone())),
            _ => None,
        };
        if let Some(m) = method {
            self.rewrites.insert(NodeId::of(e), m);
        }
    }
}

struct Apply {
    rewrites: HashMap<NodeId, String>,
}

fn call(object: Expr, method: &str, args: Vec<Expr>, span: leekscript_syntax::Span) -> Expr {
    Expr {
        kind: ExprKind::Call {
            callee: Box::new(Expr {
                kind: ExprKind::Member {
                    object: Box::new(object),
                    name: Ident {
                        name: method.to_string(),
                        span,
                    },
                    optional: false,
                },
                span,
            }),
            args,
        },
        span,
    }
}

impl VisitMut for Apply {
    fn visit_expr(&mut self, e: &mut Expr) {
        let method = self.rewrites.remove(&NodeId::of(e));
        walk_expr(self, e);
        let Some(m) = method else {
            return;
        };
        let span = e.span;
        let kind = std::mem::replace(&mut e.kind, ExprKind::Null);
        e.kind = match kind {
            ExprKind::Binary {
                op, left, right, ..
            } if compound(op).is_some() => ExprKind::Binary {
                op: BinaryOp::Assign,
                op_span: span,
                left: left.clone(),
                right: Box::new(call(*left, &m, vec![*right], span)),
            },
            ExprKind::Binary { left, right, .. } => call(*left, &m, vec![*right], span).kind,
            ExprKind::Unary { operand, .. } => call(*operand, &m, Vec::new(), span).kind,
            other => other,
        };
    }
}
