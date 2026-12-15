//! Value classes: `@value class C { T f … }` is an erased newtype. A value of `C` *is* its one
//! field: there is no object at run time.
//!
//! ```text
//! @value class CellSet {
//!     big_integer bits
//!     has(c) { return testBit(bits, c) }
//!     add(c) { bits = setBit(bits, c, true) }
//!     @operator("|") CellSet union(CellSet o) { return new CellSet(bits | o.bits) }
//! }
//! CellSet s = new CellSet(0)      // big_integer s = 0
//! s.add(12)                       // s = setBit(s, 12, true)
//! if (s.has(c)) …                 // testBit(s, c)
//! ```
//!
//! - `new C(x)` (or `C(x)`) is `x`; `v.f` is `v`; the type `C` becomes `T` everywhere, and an
//!   untyped local only ever given `C` values is declared `T` (v4 computes the bitwise operators
//!   of big integers correctly on typed values only).
//! - Instance methods become functions taking the value first (`C_has(s, c)`); one that is a
//!   single `return` is `@inline`. A call `x.m()` resolves by `x`'s static type, as for the
//!   payload enums; a call on a value whose type is not known is an error. The inlined
//!   methods are `@inline("value")`: typed (the static types guarantee the arguments have
//!   their parameters' types), and still typed where a call is not expanded.
//! - A method that assigns the field (or calls such a method on `this`) *changes the value*: it
//!   returns the new value, and a call to it is a statement rewritten `x = C_m(x, …)`. Its
//!   receiver must be assignable and simple (it is evaluated twice). A body that is one
//!   assignment of the field, `f = e` / `f op= e`, becomes `return e` / `return f op e`, so it
//!   inlines too.
//! - Static members stay in the class (`C.EMPTY`); the class goes when only instance members
//!   remain. No interface, type parameter or constructor; values compare by value (`==` is the
//!   field's), and two variables never share one.
//! - `@value class D extends C` (C a value class): D is C's field with C's methods it does not
//!   redefine; a D stands where a C is expected. Calls resolve by static type, so a redefined
//!   method must agree with C's on D's values (a specialisation, not dynamic dispatch).

use std::collections::{HashMap, HashSet};

use leekscript_analysis::{Analysis, Binding, NodeId, Type, VarId, analyze_program};
use leekscript_syntax::Span;
use leekscript_syntax::ast::*;

use crate::compile::Error;
use crate::operators::{Classes, infer_locals, table};
use crate::visit::*;

/// The value parameter of the generated functions.
const THIS: &str = "__lsxV";
/// Rounds of analysis and rewriting.
const ROUNDS: usize = 8;

struct Value {
    name: String,
    field: String,
    ty: TypeExpr,
    /// Instance method → (function, changes the value).
    methods: HashMap<String, (String, bool)>,
}

fn ident(name: &str, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Ident(name.to_string()),
        span,
    }
}

fn member(object: Expr, name: &str, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Member {
            object: Box::new(object),
            name: Ident {
                name: name.to_string(),
                span,
            },
            optional: false,
        },
        span,
    }
}

fn paren(e: Expr) -> Expr {
    let span = e.span;
    Expr {
        kind: ExprKind::Paren(Box::new(e)),
        span,
    }
}

fn named(name: &str, span: Span) -> TypeExpr {
    TypeExpr {
        kind: TypeKind::Named(name.to_string()),
        span,
    }
}

fn is_value(c: &ClassDecl) -> bool {
    c.annotations.iter().any(|a| a.name.name == "value")
}

/// `@value class D extends C` (C a `@value` class of one field): D is C's field and the
/// methods of C that D does not define, copied into D. The parent stays named for the
/// analysis (a D stands where a C is expected); calls resolve by static type, so a method D
/// redefines must agree with C's on D's values (a specialisation).
fn inherit(program: &mut Program, errors: &mut Vec<Error>) {
    let one_field = |c: &ClassDecl| {
        c.members
            .iter()
            .filter(|m| m.static_span.is_none() && matches!(m.kind, MemberKind::Field { .. }))
            .count()
    };
    let classes: HashMap<String, usize> = program
        .statements
        .iter()
        .enumerate()
        .filter_map(|(i, s)| match &s.kind {
            StmtKind::Class(c) if is_value(c) => Some((c.name.name.clone(), i)),
            _ => None,
        })
        .collect();
    let mut done: HashSet<String> = HashSet::new();
    let names: Vec<String> = classes.keys().cloned().collect();
    for name in names {
        // The chain from `name` up to its first value ancestor already done (or the root).
        let mut chain = Vec::new();
        let mut at = name.clone();
        loop {
            if done.contains(&at) || chain.contains(&at) {
                break;
            }
            chain.push(at.clone());
            let StmtKind::Class(c) = &program.statements[classes[&at]].kind else {
                unreachable!()
            };
            match &c.extends {
                Some(p) if classes.contains_key(&p.name) => at = p.name.clone(),
                _ => break,
            }
        }
        // Parents first.
        for child in chain.into_iter().rev() {
            done.insert(child.clone());
            let StmtKind::Class(c) = &program.statements[classes[&child]].kind else {
                unreachable!()
            };
            let Some(parent) = c.extends.clone() else {
                continue;
            };
            let Some(&pi) = classes.get(&parent.name) else {
                continue;
            };
            let StmtKind::Class(pc) = &program.statements[pi].kind else {
                unreachable!()
            };
            if one_field(pc) != 1 || !pc.type_params.is_empty() {
                errors.push(Error::new(
                    format!(
                        "@value class {child}: its parent {} must be a @value class of one field",
                        parent.name
                    ),
                    parent.span,
                ));
                continue;
            }
            if one_field(c) != 0 {
                errors.push(Error::new(
                    format!(
                        "@value class {child}: no field of its own (it is its parent {}'s)",
                        parent.name
                    ),
                    c.name.span,
                ));
                continue;
            }
            let own: HashSet<String> = c
                .members
                .iter()
                .filter_map(|m| match &m.kind {
                    MemberKind::Method { name, .. } if m.static_span.is_none() => {
                        Some(name.name.clone())
                    }
                    _ => None,
                })
                .collect();
            let inherited: Vec<ClassMember> = pc
                .members
                .iter()
                .filter(|m| {
                    m.static_span.is_none()
                        && match &m.kind {
                            MemberKind::Field { .. } => true,
                            MemberKind::Method { name, .. } => !own.contains(&name.name),
                            MemberKind::Constructor { .. } => false,
                        }
                })
                .cloned()
                .collect();
            let StmtKind::Class(c) = &mut program.statements[classes[&child]].kind else {
                unreachable!()
            };
            c.members.splice(0..0, inherited);
        }
    }
}

/// Lowers the value classes of `program` (spans in `source`).
pub fn run(program: &mut Program, source: &str) -> Vec<Error> {
    let mut errors = Vec::new();
    inherit(program, &mut errors);
    if !errors.is_empty() {
        return errors;
    }
    let mut values: Vec<Value> = Vec::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    for s in &program.statements {
        let StmtKind::Class(c) = &s.kind else {
            continue;
        };
        // Two instance fields or more: a struct ([`crate::structs`], after this pass).
        let instance_fields = c
            .members
            .iter()
            .filter(|m| m.static_span.is_none() && matches!(m.kind, MemberKind::Field { .. }))
            .count();
        if !is_value(c) || instance_fields >= 2 {
            continue;
        }
        let span = c.name.span;
        let value_parent = c.extends.as_ref().is_some_and(|p| {
            program.statements.iter().any(
                |s| matches!(&s.kind, StmtKind::Class(pc) if pc.name.name == p.name && is_value(pc)),
            )
        });
        if !c.type_params.is_empty()
            || (c.extends.is_some() && !value_parent)
            || !c.implements.is_empty()
            || c.interface
            || c.enum_constants.is_some()
        {
            errors.push(Error::new(
                format!(
                    "@value class {}: no type parameters, interfaces or parent but a @value class",
                    c.name.name
                ),
                span,
            ));
            continue;
        }
        let mut fields = Vec::new();
        for m in &c.members {
            match &m.kind {
                MemberKind::Field { ty, name, init } if m.static_span.is_none() => {
                    fields.push((name, ty, init));
                }
                MemberKind::Constructor { .. } => errors.push(Error::new(
                    format!(
                        "@value class {}: no constructor (`new {}(x)` is x)",
                        c.name.name, c.name.name
                    ),
                    m.span,
                )),
                _ => {}
            }
        }
        match fields.as_slice() {
            [(name, Some(ty), None)] => {
                by_name.insert(c.name.name.clone(), values.len());
                values.push(Value {
                    name: c.name.name.clone(),
                    field: name.name.clone(),
                    ty: ty.clone(),
                    methods: HashMap::new(),
                });
            }
            _ => errors.push(Error::new(
                format!(
                    "@value class {}: exactly one instance field, typed and without initialiser",
                    c.name.name
                ),
                span,
            )),
        }
    }
    if values.is_empty() || !errors.is_empty() {
        return errors;
    }
    for s in &program.statements {
        if let StmtKind::Class(c) = &s.kind
            && let Some(p) = &c.extends
            && by_name.contains_key(&p.name)
            && !by_name.contains_key(&c.name.name)
        {
            errors.push(Error::new(
                format!("{} cannot extend the @value class {}", c.name.name, p.name),
                p.span,
            ));
        }
    }
    if !errors.is_empty() {
        return errors;
    }

    // 1. In the instance methods: `this`, bare fields, methods and statics made explicit.
    {
        let a = analyze_program(program, source, 5, false);
        let mut subst = Subst {
            a: &a,
            name: String::new(),
        };
        for s in &mut program.statements {
            let StmtKind::Class(c) = &mut s.kind else {
                continue;
            };
            if !by_name.contains_key(&c.name.name) {
                continue;
            }
            subst.name = c.name.name.clone();
            for m in &mut c.members {
                if m.static_span.is_none()
                    && let MemberKind::Method { body, .. } = &mut m.kind
                {
                    subst.visit_block(body);
                }
            }
        }
    }

    // 2. Instance methods → functions; the class keeps stubs for the analysis.
    let mut taken = crate::scalars::words(program);
    let mut fresh = |base: String| {
        let mut n = base;
        while !taken.insert(n.clone()) {
            n.push('_');
        }
        n
    };
    let mut out = Vec::with_capacity(program.statements.len());
    for mut s in std::mem::take(&mut program.statements) {
        let StmtKind::Class(c) = &mut s.kind else {
            out.push(s);
            continue;
        };
        let Some(&k) = by_name.get(&c.name.name) else {
            out.push(s);
            continue;
        };
        let v = &mut values[k];
        let span = c.name.span;
        // Methods: name → (annotations, ret, params, body, span).
        let mut methods = Vec::new();
        for m in &mut c.members {
            if m.static_span.is_some() {
                continue;
            }
            if let MemberKind::Method {
                ret,
                name,
                params,
                body,
                ..
            } = &mut m.kind
            {
                let empty = Block {
                    statements: Vec::new(),
                    span: body.span,
                };
                methods.push((
                    m.annotations.clone(),
                    name.clone(),
                    ret.clone(),
                    params.clone(),
                    std::mem::replace(body, empty),
                    m.span,
                ));
            }
        }
        // The analysis needs a constructor taking the field.
        c.members.push(ClassMember {
            annotations: Vec::new(),
            access: None,
            static_span: None,
            final_span: None,
            kind: MemberKind::Constructor {
                params: vec![Param {
                    ty: Some(v.ty.clone()),
                    reference: None,
                    name: Ident {
                        name: v.field.clone(),
                        span,
                    },
                    default: None,
                    span,
                }],
                body: Block {
                    statements: Vec::new(),
                    span,
                },
            },
            span,
        });
        // Which methods change the value (directly, or through another on `this`).
        let field = v.field.clone();
        let mut changes: HashMap<String, bool> = HashMap::new();
        let mut calls: HashMap<String, HashSet<String>> = HashMap::new();
        for (_, name, _, _, body, _) in &methods {
            let mut scan = Scan {
                field: &field,
                assigns: false,
                calls: HashSet::new(),
                depth: 0,
            };
            let mut b = body.clone();
            scan.visit_block(&mut b);
            changes.insert(name.name.clone(), scan.assigns);
            calls.insert(name.name.clone(), scan.calls);
        }
        loop {
            let mut grew = false;
            for (m, cs) in &calls {
                if !changes[m] && cs.iter().any(|c| changes.get(c) == Some(&true)) {
                    changes.insert(m.clone(), true);
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        let mut functions = Vec::new();
        for (annotations, name, ret, mut params, body, mspan) in methods {
            let f = fresh(format!("{}_{}", v.name, name.name));
            let single = matches!(
                body.statements.as_slice(),
                [Stmt {
                    kind: StmtKind::Return(ReturnStmt {
                        optional: false,
                        value: Some(_)
                    }),
                    ..
                }]
            );
            // An `@inline` method with a statement body is a block function
            // ([`crate::blocks`]): its other parameters untyped, its receiver the caller's
            // variable (assigning the field updates it in place).
            let block = !single && annotations.iter().any(|a| a.name.name == "inline");
            let mutates = changes[&name.name] && !block;
            v.methods.insert(name.name.clone(), (f.clone(), mutates));
            let mut body = body;
            let mut ret = ret;
            if block {
                ret = None;
                for p in &mut params {
                    p.ty = None;
                }
                Bare(&field).visit_block(&mut body);
            }
            if mutates {
                if has_value_return(&body) {
                    errors.push(Error::new(
                        format!(
                            "{}.{} changes the value: it cannot return one",
                            v.name, name.name
                        ),
                        name.span,
                    ));
                    continue;
                }
                body = changing_body(body, &field);
                ret = Some(named(&v.name, name.span));
            }
            let mut annotations: Vec<Annotation> = annotations
                .into_iter()
                .filter(|a| a.name.name != "operator")
                .collect();
            // (after `changing_body`: `f = e` became `return e`)
            let single = matches!(
                body.statements.as_slice(),
                [Stmt {
                    kind: StmtKind::Return(ReturnStmt {
                        optional: false,
                        value: Some(_)
                    }),
                    ..
                }]
            ) && params
                .iter()
                .all(|p| p.default.is_none() && p.reference.is_none());
            let user_inline = annotations.iter().any(|a| a.name.name == "inline");
            if !block && (single || user_inline) {
                // `@inline("value")`: expanded where it can be, the types kept where not.
                annotations.retain(|a| a.name.name != "inline");
                annotations.push(Annotation {
                    name: Ident {
                        name: "inline".into(),
                        span: name.span,
                    },
                    args: vec![AnnotationArg {
                        name: None,
                        value: Expr {
                            kind: ExprKind::String(StringLit {
                                raw: "\"value\"".into(),
                                value: "value".into(),
                            }),
                            span: name.span,
                        },
                    }],
                    span: name.span,
                });
            }
            // (typed even in a block method: calls on it resolve by its type)
            let mut all = vec![Param {
                ty: Some(named(&v.name, name.span)),
                reference: None,
                name: Ident {
                    name: THIS.into(),
                    span: name.span,
                },
                default: None,
                span: name.span,
            }];
            all.extend(params);
            functions.push(Stmt {
                kind: StmtKind::Function(Box::new(FunctionDecl {
                    annotations,
                    name: Ident {
                        name: f,
                        span: name.span,
                    },
                    type_params: Vec::new(),
                    params: all,
                    ret: ret.map(ReturnSpec::Type),
                    body,
                })),
                span: mspan,
            });
        }
        out.push(s);
        out.extend(functions);
    }
    program.statements = out;
    if !errors.is_empty() {
        return errors;
    }

    // 3. Calls and field reads, by static type.
    let value_names: HashSet<String> = values
        .iter()
        .flat_map(|v| v.methods.keys().cloned().chain([v.field.clone()]))
        .collect();
    let mut other_names: HashSet<String> = HashSet::new();
    for s in &program.statements {
        if let StmtKind::Class(c) = &s.kind
            && !by_name.contains_key(&c.name.name)
        {
            for m in &c.members {
                match &m.kind {
                    MemberKind::Method { name, .. } | MemberKind::Field { name, .. } => {
                        other_names.insert(name.name.clone());
                    }
                    MemberKind::Constructor { .. } => {}
                }
            }
        }
    }
    let (ops, _) = table(program);
    let mut unresolved = Vec::new();
    for _ in 0..ROUNDS {
        let a = analyze_program(program, source, 5, false);
        let locals = infer_locals(program, &a, &ops);
        let mut plan = Plan {
            classes: Classes {
                a: &a,
                locals: &locals,
                operators: &ops,
            },
            values: &values,
            by_name: &by_name,
            value_names: &value_names,
            other_names: &other_names,
            statements: HashSet::new(),
            callees: HashSet::new(),
            rewrites: HashMap::new(),
            errors: &mut errors,
            unresolved: Vec::new(),
        };
        walk_program(&mut plan, program);
        unresolved = plan.unresolved;
        if plan.rewrites.is_empty() {
            break;
        }
        let rewrites = plan.rewrites;
        walk_program(&mut Apply { rewrites }, program);
    }
    for (name, span) in unresolved {
        errors.push(Error::new(
            format!("`.{name}`: the type of this value is not known (declare it, e.g. `C x = …`)"),
            span,
        ));
    }
    if !errors.is_empty() {
        return errors;
    }

    // 4. Untyped locals of a value class get the field's type; then the types and classes go.
    {
        let a = analyze_program(program, source, 5, false);
        let locals = infer_locals(program, &a, &ops);
        let mut nulls = Nulls {
            a: &a,
            maybe: HashSet::new(),
        };
        walk_program(&mut nulls, program);
        walk_program(
            &mut TypeLocals {
                a: &a,
                locals: &locals,
                nullable: &nulls.maybe,
                values: &values,
                by_name: &by_name,
            },
            program,
        );
    }
    let mut erase = Erase {
        values: &values,
        by_name: &by_name,
        errors: &mut errors,
    };
    walk_program(&mut erase, program);
    if !errors.is_empty() {
        return errors;
    }
    // A member of a value class left on a scalar: its receiver's type was not known (and
    // another class has a member of that name, so step 3 took it for that class's).
    {
        let a = analyze_program(program, source, 5, false);
        let mut left = Leftovers {
            a: &a,
            names: &value_names,
            found: Vec::new(),
        };
        walk_program(&mut left, program);
        for (name, span) in left.found {
            errors.push(Error::new(
                format!(
                    "`.{name}` on a value of a @value class whose type was not known here (declare it)"
                ),
                span,
            ));
        }
    }
    program.statements.retain_mut(|s| {
        let StmtKind::Class(c) = &mut s.kind else {
            return true;
        };
        if !by_name.contains_key(&c.name.name) {
            return true;
        }
        c.members.retain(|m| m.static_span.is_some());
        c.annotations.retain(|a| a.name.name != "value");
        !c.members.is_empty()
    });
    errors
}

/// Rewrites one value class's instance-method bodies: `this` → the value parameter, bare
/// fields and methods → members of it, bare statics → members of the class.
struct Subst<'a> {
    a: &'a Analysis,
    name: String,
}

impl Subst<'_> {
    fn mine(&self, c: usize) -> bool {
        self.a.classes.get(c).is_some_and(|i| i.name == self.name)
    }
}

impl VisitMut for Subst<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        let span = e.span;
        if matches!(e.kind, ExprKind::This) {
            e.kind = ExprKind::Ident(THIS.into());
            return;
        }
        if matches!(e.kind, ExprKind::Ident(_)) {
            match self.a.bindings.get(&NodeId::of(e)) {
                Some(Binding::Field(c, f) | Binding::Method(c, f)) if self.mine(*c) => {
                    *e = member(ident(THIS, span), f, span);
                    return;
                }
                Some(Binding::StaticField(c, f) | Binding::StaticMethod(c, f)) if self.mine(*c) => {
                    *e = member(ident(&self.name, span), f, span);
                    return;
                }
                _ => {}
            }
        }
        walk_expr(self, e);
    }
}

/// `__lsxV.field` → `__lsxV` (a block method's receiver is the field's value itself).
struct Bare<'a>(&'a str);

impl VisitMut for Bare<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Member { object, name, .. } = &e.kind
            && name.name == self.0
            && matches!(&object.kind, ExprKind::Ident(n) if n == THIS)
        {
            e.kind = ExprKind::Ident(THIS.into());
            return;
        }
        walk_expr(self, e);
    }
}

/// Whether `e` is the value (`__lsxV` or `__lsxV.field`).
fn is_this(e: &Expr, field: &str) -> bool {
    match &e.kind {
        ExprKind::Ident(n) => n == THIS,
        ExprKind::Paren(x) => is_this(x, field),
        ExprKind::Member { object, name, .. } => {
            name.name == field && matches!(&object.kind, ExprKind::Ident(n) if n == THIS)
        }
        _ => false,
    }
}

/// A method body's assignments of the value, and the methods it calls on it.
struct Scan<'a> {
    field: &'a str,
    assigns: bool,
    calls: HashSet<String>,
    /// Inside a nested function.
    depth: usize,
}

impl VisitMut for Scan<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        match &e.kind {
            ExprKind::Binary { op, left, .. }
                if op.is_assignment() && is_this(left, self.field) =>
            {
                self.assigns = true;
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
            } if is_this(operand, self.field) => self.assigns = true,
            ExprKind::Call { callee, .. } => {
                if let ExprKind::Member { object, name, .. } = &callee.kind
                    && matches!(&object.kind, ExprKind::Ident(n) if n == THIS)
                {
                    self.calls.insert(name.name.clone());
                }
            }
            ExprKind::Function(_) | ExprKind::Lambda(_) => {
                self.depth += 1;
                walk_expr(self, e);
                self.depth -= 1;
                return;
            }
            _ => {}
        }
        walk_expr(self, e);
    }
}

/// Whether a body returns a value (outside nested functions).
fn has_value_return(body: &Block) -> bool {
    struct Find(bool);
    impl VisitMut for Find {
        fn visit_stmt(&mut self, s: &mut Stmt) {
            if let StmtKind::Return(r) = &s.kind
                && r.value.is_some()
            {
                self.0 = true;
            }
            walk_stmt(self, s);
        }
        fn visit_expr(&mut self, e: &mut Expr) {
            if !matches!(e.kind, ExprKind::Function(_) | ExprKind::Lambda(_)) {
                walk_expr(self, e);
            }
        }
    }
    let mut f = Find(false);
    f.visit_block(&mut body.clone());
    f.0
}

/// The base operator of a compound assignment.
fn base_op(op: BinaryOp) -> Option<BinaryOp> {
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
        ShrAssign => Shr,
        UShrAssign => UShr,
        BitAndAssign => BitAnd,
        BitOrAssign => BitOr,
        BitXorAssign => BitXor,
        _ => return None,
    })
}

/// The body of a method that changes the value, returning the new value.
fn changing_body(mut body: Block, field: &str) -> Block {
    let span = body.span;
    let ret = |value: Expr, span: Span| Stmt {
        kind: StmtKind::Return(ReturnStmt {
            optional: false,
            value: Some(value),
        }),
        span,
    };
    // `f = e` → `return e`; `f op= e` → `return f op e`.
    if let [s] = body.statements.as_slice()
        && let StmtKind::Expr(e) = &s.kind
        && let ExprKind::Binary {
            op,
            op_span,
            left,
            right,
        } = &e.kind
        && is_this(left, field)
    {
        let value = if *op == BinaryOp::Assign {
            Some((**right).clone())
        } else {
            base_op(*op).map(|b| Expr {
                kind: ExprKind::Binary {
                    op: b,
                    op_span: *op_span,
                    left: Box::new(ident(THIS, left.span)),
                    right: Box::new(paren((**right).clone())),
                },
                span: e.span,
            })
        };
        if let Some(value) = value {
            return Block {
                statements: vec![ret(value, s.span)],
                span,
            };
        }
    }
    struct Returns;
    impl VisitMut for Returns {
        fn visit_stmt(&mut self, s: &mut Stmt) {
            if let StmtKind::Return(r) = &mut s.kind
                && r.value.is_none()
            {
                r.value = Some(ident(THIS, s.span));
            }
            walk_stmt(self, s);
        }
        fn visit_expr(&mut self, e: &mut Expr) {
            if !matches!(e.kind, ExprKind::Function(_) | ExprKind::Lambda(_)) {
                walk_expr(self, e);
            }
        }
    }
    Returns.visit_block(&mut body);
    let end = Span {
        start: span.end,
        end: span.end,
    };
    body.statements.push(ret(ident(THIS, end), end));
    body
}

/// Whether `e` may be assigned and evaluated twice.
fn simple_place(e: &Expr) -> bool {
    fn simple(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Ident(_) | ExprKind::This | ExprKind::Number(_) | ExprKind::String(_) => true,
            ExprKind::Paren(x) => simple(x),
            ExprKind::Member { object, .. } => simple(object),
            ExprKind::Index { target, index, .. } => simple(target) && simple(index),
            _ => false,
        }
    }
    match &e.kind {
        ExprKind::Ident(_) => true,
        ExprKind::Member { object, .. } => simple(object),
        ExprKind::Index { target, index, .. } => simple(target) && simple(index),
        _ => false,
    }
}

enum Rewrite {
    /// `x.m(a)` → `f(x, a)`, or `x = f(x, a)`.
    Call(String, bool),
    /// `x.f` → `x`.
    Field,
}

struct Plan<'a> {
    classes: Classes<'a>,
    values: &'a [Value],
    by_name: &'a HashMap<String, usize>,
    /// The value classes' method and field names.
    value_names: &'a HashSet<String>,
    /// The other classes' member names.
    other_names: &'a HashSet<String>,
    /// Expressions that are statements.
    statements: HashSet<NodeId>,
    /// Callees of calls.
    callees: HashSet<NodeId>,
    rewrites: HashMap<NodeId, Rewrite>,
    errors: &'a mut Vec<Error>,
    unresolved: Vec<(String, Span)>,
}

impl Plan<'_> {
    fn value_of(&self, e: &Expr) -> Option<&Value> {
        let c = self.classes.class_of(e)?;
        let k = self.by_name.get(&self.classes.a.classes.get(c)?.name)?;
        Some(&self.values[*k])
    }
}

impl VisitMut for Plan<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Expr(e) = &s.kind {
            self.statements.insert(NodeId::of(e));
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Call { callee, .. } = &e.kind {
            self.callees.insert(NodeId::of(&**callee));
        }
        walk_expr(self, e);
        let id = NodeId::of(e);
        match &e.kind {
            ExprKind::Call { callee, .. } => {
                let ExprKind::Member {
                    object,
                    name,
                    optional: false,
                } = &callee.kind
                else {
                    return;
                };
                match self.value_of(object) {
                    Some(v) => match v.methods.get(&name.name) {
                        Some((f, changes)) => {
                            if *changes && !self.statements.contains(&id) {
                                self.errors.push(Error::new(
                                    format!(
                                        "`.{}()` changes the value: call it as a statement",
                                        name.name
                                    ),
                                    name.span,
                                ));
                            } else if *changes && !simple_place(object) {
                                self.errors.push(Error::new(
                                    format!(
                                        "`.{}()` changes the value: its receiver must be a variable, a field or an element with a simple index",
                                        name.name
                                    ),
                                    object.span,
                                ));
                            } else {
                                self.rewrites.insert(id, Rewrite::Call(f.clone(), *changes));
                            }
                        }
                        None => self.errors.push(Error::new(
                            format!("{} has no method {}", v.name, name.name),
                            name.span,
                        )),
                    },
                    None if self.value_names.contains(&name.name)
                        && !self.other_names.contains(&name.name) =>
                    {
                        self.unresolved
                            .push((format!("{}()", name.name), name.span));
                    }
                    None => {}
                }
            }
            ExprKind::Member {
                object,
                name,
                optional: false,
            } if !self.callees.contains(&id) => match self.value_of(object) {
                Some(v) if v.field == name.name => {
                    self.rewrites.insert(id, Rewrite::Field);
                }
                Some(v) => self.errors.push(Error::new(
                    format!("{} has no field {}", v.name, name.name),
                    name.span,
                )),
                None if self.value_names.contains(&name.name)
                    && !self.other_names.contains(&name.name)
                    && !matches!(&object.kind, ExprKind::Ident(n) if self.by_name.contains_key(n)) =>
                {
                    self.unresolved.push((name.name.clone(), name.span));
                }
                None => {}
            },
            _ => {}
        }
    }
}

struct Apply {
    rewrites: HashMap<NodeId, Rewrite>,
}

impl VisitMut for Apply {
    fn visit_expr(&mut self, e: &mut Expr) {
        let r = self.rewrites.remove(&NodeId::of(e));
        walk_expr(self, e);
        match r {
            Some(Rewrite::Field) => {
                if let ExprKind::Member { object, .. } =
                    std::mem::replace(&mut e.kind, ExprKind::Null)
                {
                    *e = *object;
                }
            }
            Some(Rewrite::Call(f, assign)) => {
                let span = e.span;
                let ExprKind::Call { callee, args } = &mut e.kind else {
                    return;
                };
                let name_span = match &callee.kind {
                    ExprKind::Member { name, .. } => name.span,
                    _ => callee.span,
                };
                let old = std::mem::replace(&mut **callee, ident(&f, name_span));
                let ExprKind::Member { object, .. } = old.kind else {
                    return;
                };
                let place = (*object).clone();
                args.insert(0, *object);
                if assign {
                    let call = std::mem::replace(&mut e.kind, ExprKind::Null);
                    e.kind = ExprKind::Binary {
                        op: BinaryOp::Assign,
                        op_span: name_span,
                        left: Box::new(place),
                        right: Box::new(Expr { kind: call, span }),
                    };
                }
            }
            None => {}
        }
    }
}

/// Whether a value of `e` may be null: its static type, or the declared type of the field,
/// method or function it reads, admits null.
fn may_be_null(a: &Analysis, e: &Expr) -> bool {
    let admits = |t: &Type| match t {
        Type::Null => true,
        Type::Union(xs) => xs.contains(&Type::Null),
        _ => false,
    };
    if a.types.get(&NodeId::of(e)).is_some_and(admits) {
        return true;
    }
    match &e.kind {
        ExprKind::Null => true,
        ExprKind::Paren(x) => may_be_null(a, x),
        ExprKind::Ternary {
            then, otherwise, ..
        } => may_be_null(a, then) || may_be_null(a, otherwise),
        ExprKind::Binary {
            op: BinaryOp::Assign,
            right,
            ..
        } => may_be_null(a, right),
        // A field or method of any class with that name declared nullable (the receiver's
        // class may not be known here: conservative).
        ExprKind::Member { name, .. } => a.classes.iter().any(|c| {
            c.fields
                .iter()
                .any(|f| f.name == name.name && f.declared.as_ref().is_some_and(admits))
        }),
        ExprKind::Call { callee, .. } => match &callee.kind {
            ExprKind::Member { name, .. } => a.classes.iter().any(|c| {
                c.methods.iter().any(|m| {
                    m.name == name.name
                        && a.funcs
                            .get(m.func)
                            .is_some_and(|f| f.ret_declared && admits(&f.ret))
                })
            }),
            _ => false,
        },
        _ => false,
    }
}

/// The locals some value given to may be null.
struct Nulls<'a> {
    a: &'a Analysis,
    maybe: HashSet<VarId>,
}

impl VisitMut for Nulls<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Var(d) = &s.kind {
            for i in &d.items {
                if let Some(&v) = self.a.decls.get(&NodeId::of(i))
                    && i.init.as_ref().is_none_or(|e| may_be_null(self.a, e))
                {
                    self.maybe.insert(v);
                }
            }
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Binary {
            op: BinaryOp::Assign,
            left,
            right,
            ..
        } = &e.kind
            && let Some(Binding::Local(v)) = self.a.bindings.get(&NodeId::of(&**left))
            && may_be_null(self.a, right)
        {
            self.maybe.insert(*v);
        }
        walk_expr(self, e);
    }
}

/// `var x = <value>` → `T x = …` (`T? x` when a value may be null) for the untyped locals only
/// given values of a value class.
struct TypeLocals<'a> {
    a: &'a Analysis,
    locals: &'a HashMap<VarId, Type>,
    nullable: &'a HashSet<VarId>,
    values: &'a [Value],
    by_name: &'a HashMap<String, usize>,
}

impl VisitMut for TypeLocals<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Var(d) = &mut s.kind
            && matches!(d.kind, DeclKind::Var(_))
        {
            let mut class = None;
            let mut all = !d.items.is_empty();
            let mut null = false;
            for i in &d.items {
                let var = self.a.decls.get(&NodeId::of(i));
                null |= var.is_some_and(|v| self.nullable.contains(v));
                let k = var
                    .and_then(|v| self.locals.get(v))
                    .and_then(|t| match t {
                        Type::Instance(c) => self.a.classes.get(*c),
                        _ => None,
                    })
                    .and_then(|info| self.by_name.get(&info.name).copied());
                match (k, class) {
                    (Some(k), None) => class = Some(k),
                    (Some(k), Some(c)) if k == c => {}
                    _ => all = false,
                }
            }
            if all && let Some(k) = class {
                let t = self.values[k].ty.clone();
                d.kind = DeclKind::Typed(if null {
                    TypeExpr {
                        span: t.span,
                        kind: TypeKind::Nullable(Box::new(t)),
                    }
                } else {
                    t
                });
            }
        }
        walk_stmt(self, s);
    }
}

/// The types `C` → `T`, and `new C(x)` → `x`.
struct Erase<'a> {
    values: &'a [Value],
    by_name: &'a HashMap<String, usize>,
    errors: &'a mut Vec<Error>,
}

impl Erase<'_> {
    /// `C(args)` with `C` a value class.
    fn construction(&self, e: &Expr) -> Option<usize> {
        let ExprKind::Call { callee, .. } = &e.kind else {
            return None;
        };
        match &callee.kind {
            ExprKind::Ident(n) => self.by_name.get(n).copied(),
            _ => None,
        }
    }

    /// Whether the base of the call/member/index chain `e` constructs a value class.
    fn chain_base_constructs(&self, e: &Expr) -> bool {
        if self.construction(e).is_some() {
            return true;
        }
        match &e.kind {
            // A method call already rewritten: the receiver is the first argument.
            ExprKind::Call { callee, args } if matches!(&callee.kind, ExprKind::Ident(f) if self.values.iter().any(|v| v.methods.values().any(|(g, _)| g == f))) => {
                args.first().is_some_and(|a| self.chain_base_constructs(a))
            }
            ExprKind::Call { callee, .. } => self.chain_base_constructs(callee),
            ExprKind::Member { object, .. } => self.chain_base_constructs(object),
            ExprKind::Index { target, .. } => self.chain_base_constructs(target),
            _ => false,
        }
    }
}

impl VisitMut for Erase<'_> {
    fn visit_type(&mut self, t: &mut TypeExpr) {
        match &mut t.kind {
            TypeKind::Named(n) if self.by_name.contains_key(n) => {
                let span = t.span;
                *t = self.values[self.by_name[n]].ty.clone();
                t.span = span;
            }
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
        if let ExprKind::Binary {
            op: BinaryOp::Instanceof,
            right,
            ..
        } = &e.kind
            && matches!(&right.kind, ExprKind::Ident(n) if self.by_name.contains_key(n))
        {
            self.errors.push(Error::new(
                "a @value class has no instances: `instanceof` cannot test it",
                span,
            ));
            return;
        }
        // `new C(x).m()` is parsed `new (C(x).m())`: the `new` goes with the construction at
        // the base of the chain.
        if let ExprKind::Unary {
            op: UnaryOp::New,
            operand,
            ..
        } = &mut e.kind
            && self.construction(operand).is_none()
            && self.chain_base_constructs(operand)
        {
            let inner = std::mem::replace(&mut **operand, ident("", span));
            *e = inner;
        }
        // `new C(x)` / `C(x)` → `(x)`, before the argument is visited.
        let bare = self.construction(e).is_some();
        let call = match &mut e.kind {
            ExprKind::Unary {
                op: UnaryOp::New,
                operand,
                ..
            } if self.construction(operand).is_some() => Some(&mut **operand),
            _ if bare => Some(&mut *e),
            _ => None,
        };
        if let Some(call) = call {
            let k = self.construction(call).expect("checked");
            let ExprKind::Call { args, .. } = &mut call.kind else {
                return;
            };
            if args.len() != 1 {
                self.errors.push(Error::new(
                    format!("new {}(x) takes its one value", self.values[k].name),
                    span,
                ));
                return;
            }
            let x = args.pop().expect("one argument");
            *e = paren(x);
        }
        walk_expr(self, e);
    }
}

/// Member reads of value-class names on scalar values.
struct Leftovers<'a> {
    a: &'a Analysis,
    names: &'a HashSet<String>,
    found: Vec<(String, Span)>,
}

impl VisitMut for Leftovers<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Member { object, name, .. } = &e.kind
            && self.names.contains(&name.name)
        {
            let scalar = |t: &Type| matches!(t, Type::Int | Type::Real | Type::Big | Type::Bool);
            let t = self.a.types.get(&NodeId::of(&**object));
            let is_scalar = match t {
                Some(Type::Union(xs)) => {
                    xs.iter().all(|x| *x == Type::Null || scalar(x)) && xs.iter().any(scalar)
                }
                Some(t) => scalar(t),
                None => false,
            };
            if is_scalar {
                self.found.push((name.name.clone(), name.span));
            }
        }
        walk_expr(self, e);
    }
}
