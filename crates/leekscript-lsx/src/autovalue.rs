//! Automatic value classes: a class that may be an erased newtype without any observable
//! difference is made `@value` ([`crate::values`]).
//!
//! The class: one instance field of a primitive type (`integer`, `real`, `boolean`, `string`,
//! `big_integer`), no initialiser, set only by the one constructor
//! `constructor(T x) { this.f = x }`; no parent, subclass, interface, type parameter or class
//! annotation; no method named `string` (string conversions call it). Its field is never
//! written after construction (any write of a member of that name disqualifies), and its
//! methods use `this` only to reach members: the instances are immutable, so sharing one or
//! copying its value cannot be told apart.
//!
//! Nor can identity, if no instance ever reaches a place that observes it. Every instance
//! comes from `new C(…)`; each expression that may hold one (by its static type, or an
//! untyped local's inferred one) must stand where the value is only used as one:
//!
//! - the receiver of a member access or method call (`x.f`, `x.m()`), a member of the class;
//! - stored into a destination declared exactly `C`, `C?` or `Array<C>`: a local (or an
//!   untyped local only ever given `C` values), a global, a field, an array element, a
//!   parameter of a user function, method or constructor, a declared return;
//! - an `Array<C>` indexed, iterated (`for (var x in a)`), counted, or pushed into;
//! - compared with `null`, discarded (an expression statement), or inside parentheses,
//!   ternary branches and array literals standing in such a place.
//!
//! Anything else (`==` between instances, string conversion, a system function, an untyped
//! parameter, field or return, `instanceof`, a `Set` or `Map`) keeps the class an object.

use std::collections::{HashMap, HashSet};

use leekscript_analysis::{Analysis, Binding, ClassId, FuncId, NodeId, Type, analyze_program};
use leekscript_syntax::ast::*;

use crate::operators::{infer_locals, table};
use crate::visit::*;

const PRIMITIVES: &[&str] = &["integer", "real", "boolean", "string", "big_integer"];

struct Candidate {
    field: String,
    /// Instance members (the field and the methods).
    members: HashSet<String>,
}

/// Makes the qualifying classes of `program` `@value`; returns how many.
pub fn run(program: &mut Program, source: &str) -> usize {
    let a = analyze_program(program, source, 5, false);
    let mut cands: HashMap<ClassId, Candidate> = HashMap::new();
    for s in &program.statements {
        if let StmtKind::Class(c) = &s.kind
            && let Some(&cid) = a.class_names.get(&c.name.name)
            && let Some(cand) = candidate(c)
        {
            cands.insert(cid, cand);
        }
    }
    if cands.is_empty() {
        return 0;
    }
    // No subclass.
    for c in &a.classes {
        if let Some(p) = c.parent {
            cands.remove(&p);
        }
    }
    let (ops, _) = table(program);
    let locals = infer_locals(program, &a, &ops);
    let mut check = Check {
        a: &a,
        cands: &cands,
        locals: &locals,
        allowed: HashMap::new(),
        funcs: Vec::new(),
        class: Vec::new(),
        in_ctor: false,
        bad: HashSet::new(),
    };
    walk_program(&mut check, program);
    let bad = check.bad;
    let chosen: HashSet<String> = cands
        .keys()
        .filter(|c| !bad.contains(c))
        .map(|c| a.classes[*c].name.clone())
        .collect();
    for s in &mut program.statements {
        if let StmtKind::Class(c) = &mut s.kind
            && chosen.contains(&c.name.name)
        {
            c.members
                .retain(|m| !matches!(m.kind, MemberKind::Constructor { .. }));
            c.annotations.push(Annotation {
                name: Ident {
                    name: "value".to_string(),
                    span: c.name.span,
                },
                args: Vec::new(),
                span: c.name.span,
            });
        }
    }
    chosen.len()
}

/// The class's shape qualifies: its field, type and member names.
fn candidate(c: &ClassDecl) -> Option<Candidate> {
    if !c.annotations.is_empty()
        || !c.type_params.is_empty()
        || c.extends.is_some()
        || !c.implements.is_empty()
        || c.interface
        || c.enum_constants.is_some()
    {
        return None;
    }
    let mut field = None;
    let mut ctors = 0;
    let mut members = HashSet::new();
    for m in &c.members {
        match &m.kind {
            MemberKind::Field { ty, name, init } if m.static_span.is_none() => {
                let ty = match ty.as_ref().map(|t| &t.kind) {
                    Some(TypeKind::Named(n)) if PRIMITIVES.contains(&n.as_str()) => n.clone(),
                    _ => return None,
                };
                if field.is_some() || init.is_some() {
                    return None;
                }
                field = Some((name.name.clone(), ty));
            }
            MemberKind::Method { name, .. } if m.static_span.is_none() => {
                if name.name == "string" {
                    return None;
                }
                members.insert(name.name.clone());
            }
            MemberKind::Constructor { .. } => ctors += 1,
            _ => {}
        }
    }
    let (field, ty) = field?;
    // The one constructor: `constructor(T x) { this.f = x }` (or `f = x`).
    let trivial = c.members.iter().any(|m| {
        let MemberKind::Constructor { params, body } = &m.kind else {
            return false;
        };
        let [p] = params.as_slice() else {
            return false;
        };
        let typed = matches!(p.ty.as_ref().map(|t| &t.kind), Some(TypeKind::Named(n)) if *n == ty);
        let [
            Stmt {
                kind:
                    StmtKind::Expr(Expr {
                        kind:
                            ExprKind::Binary {
                                op: BinaryOp::Assign,
                                left,
                                right,
                                ..
                            },
                        ..
                    }),
                ..
            },
        ] = body.statements.as_slice()
        else {
            return false;
        };
        let target = match &left.kind {
            ExprKind::Member { object, name, .. } => {
                matches!(object.kind, ExprKind::This) && name.name == field
            }
            ExprKind::Ident(n) => *n == field,
            _ => false,
        };
        let value = matches!(&right.kind, ExprKind::Ident(n) if *n == p.name.name);
        typed && p.default.is_none() && p.reference.is_none() && target && value
    });
    if ctors != 1 || !trivial {
        return None;
    }
    members.insert(field.clone());
    Some(Candidate { field, members })
}

/// Which candidates a place accepts.
#[derive(Clone)]
enum Accepts {
    /// Any (a receiver, a discarded value, a null comparison).
    All,
    /// This class only (its values or arrays of them).
    Class(ClassId),
}

struct Check<'a> {
    a: &'a Analysis,
    cands: &'a HashMap<ClassId, Candidate>,
    locals: &'a HashMap<leekscript_analysis::VarId, Type>,
    allowed: HashMap<NodeId, Accepts>,
    /// Enclosing functions (methods, lambdas).
    funcs: Vec<FuncId>,
    class: Vec<Option<ClassId>>,
    in_ctor: bool,
    bad: HashSet<ClassId>,
}

/// The candidate class `t` is exactly (`C`, `C?`), or whose array it is (`Array<C>`).
fn exact(t: &Type) -> Option<ClassId> {
    match t {
        Type::Instance(c) => Some(*c),
        Type::Union(xs) => match xs.as_slice() {
            [Type::Instance(c), Type::Null] | [Type::Null, Type::Instance(c)] => Some(*c),
            _ => None,
        },
        Type::Array(x) => match &**x {
            Type::Instance(c) => Some(*c),
            Type::Union(_) => exact(x),
            _ => None,
        },
        _ => None,
    }
}

/// Every candidate class `t` mentions.
fn mentions(t: &Type, out: &mut Vec<ClassId>) {
    match t {
        Type::Instance(c) => out.push(*c),
        Type::Union(xs) => xs.iter().for_each(|x| mentions(x, out)),
        Type::Array(x) | Type::Set(x) | Type::Interval(x) => mentions(x, out),
        Type::Map(k, v) => {
            mentions(k, out);
            mentions(v, out);
        }
        _ => {}
    }
}

impl Check<'_> {
    fn allow(&mut self, e: &Expr, how: Accepts) {
        self.allowed.insert(NodeId::of(e), how);
    }

    /// A destination of declared type `t` (`None`: untyped).
    fn store(&mut self, e: &Expr, t: Option<&Type>) {
        if let Some(c) = t.and_then(exact) {
            self.allow(e, Accepts::Class(c));
        }
    }

    /// The static type of a local read (its inferred type when untyped).
    fn types(&self, e: &Expr) -> Vec<ClassId> {
        let mut out = Vec::new();
        if let Some(t) = self.a.types.get(&NodeId::of(e)) {
            mentions(t, &mut out);
        }
        if let ExprKind::Ident(_) = &e.kind
            && let Some(Binding::Local(v)) = self.a.bindings.get(&NodeId::of(e))
            && let Some(t) = self.locals.get(v)
        {
            mentions(t, &mut out);
        }
        out.retain(|c| self.cands.contains_key(c));
        out
    }

    /// The declared type of parameter `i` of every callee `callee` may be.
    fn param_types(&self, callee: &Expr, i: usize, n: usize) -> Option<Type> {
        let funcs: Vec<FuncId> = match (&callee.kind, self.a.bindings.get(&NodeId::of(callee))) {
            (_, Some(Binding::Function(f))) => vec![*f],
            (_, Some(Binding::Class(k))) => self.a.classes[*k]
                .constructors
                .iter()
                .filter(|m| m.min <= n && n <= m.max)
                .map(|m| m.func)
                .collect(),
            (ExprKind::Member { name, .. }, _) => self
                .a
                .classes
                .iter()
                .flat_map(|c| c.methods.iter().chain(&c.static_methods))
                .filter(|m| m.name == name.name)
                .map(|m| m.func)
                .collect(),
            _ => Vec::new(),
        };
        let mut common: Option<Type> = None;
        for f in funcs {
            let t = self
                .a
                .funcs
                .get(f)
                .and_then(|f| f.params.get(i))
                .and_then(|&v| self.a.vars[v].declared.clone())?;
            match &common {
                None => common = Some(t),
                Some(c) if *c == t => {}
                _ => return None,
            }
        }
        common
    }
}

impl VisitMut for Check<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &s.kind {
            StmtKind::Var(d) => {
                for i in &d.items {
                    if let Some(init) = &i.init
                        && let Some(&v) = self.a.decls.get(&NodeId::of(i))
                    {
                        let t = self.a.vars[v]
                            .declared
                            .clone()
                            .or_else(|| self.locals.get(&v).cloned());
                        self.store(init, t.as_ref());
                    }
                }
            }
            StmtKind::Global(g) => {
                let c = g.ty.as_ref().and_then(|t| match &t.kind {
                    TypeKind::Named(n) => self.a.class_names.get(n).copied(),
                    TypeKind::Nullable(x) => match &x.kind {
                        TypeKind::Named(n) => self.a.class_names.get(n).copied(),
                        _ => None,
                    },
                    TypeKind::Array(Some(x)) => match &x.kind {
                        TypeKind::Named(n) => self.a.class_names.get(n).copied(),
                        _ => None,
                    },
                    _ => None,
                });
                if let Some(c) = c {
                    for i in &g.items {
                        if let Some(init) = &i.init {
                            self.allow(init, Accepts::Class(c));
                        }
                    }
                }
            }
            StmtKind::Return(r) => {
                if let Some(e) = &r.value
                    && let Some(f) = self.funcs.last().and_then(|f| self.a.funcs.get(*f))
                    && f.ret_declared
                    && !r.optional
                {
                    let ret = f.ret.clone();
                    self.store(e, Some(&ret));
                }
            }
            StmtKind::Expr(e) => self.allow(e, Accepts::All),
            StmtKind::ForIn(f) => {
                let typed = !matches!(f.value.decl, ForDecl::None)
                    && f.key
                        .as_ref()
                        .is_none_or(|k| !matches!(k.decl, ForDecl::None));
                if typed
                    && let Some(t) = self.a.types.get(&NodeId::of(&f.iterable))
                    && matches!(t, Type::Array(_))
                    && let Some(c) = exact(t)
                {
                    self.allow(&f.iterable, Accepts::Class(c));
                }
            }
            StmtKind::Function(f) => {
                let fid = self.a.func_nodes.get(&NodeId::of(&**f)).copied();
                if let Some(fid) = fid {
                    self.funcs.push(fid);
                }
                walk_stmt(self, s);
                if fid.is_some() {
                    self.funcs.pop();
                }
                return;
            }
            StmtKind::Class(c) => {
                self.class
                    .push(self.a.class_names.get(&c.name.name).copied());
                walk_stmt(self, s);
                self.class.pop();
                return;
            }
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        let fid = self.a.func_nodes.get(&NodeId::of(&*m)).copied();
        let ctor = matches!(m.kind, MemberKind::Constructor { .. })
            && self
                .class
                .last()
                .copied()
                .flatten()
                .is_some_and(|c| self.cands.contains_key(&c));
        if let Some(fid) = fid {
            self.funcs.push(fid);
        }
        let outer = std::mem::replace(&mut self.in_ctor, ctor);
        walk_member(self, m);
        self.in_ctor = outer;
        if fid.is_some() {
            self.funcs.pop();
        }
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        // This node: allowed by its parent?
        let here = self.allowed.get(&NodeId::of(&*e)).cloned();
        for c in self.types(e) {
            let ok = match &here {
                Some(Accepts::All) => true,
                Some(Accepts::Class(k)) => *k == c,
                None => false,
            };
            if !ok {
                self.bad.insert(c);
            }
        }
        // `this` in a candidate's method: only to reach members.
        if let ExprKind::This = &e.kind
            && here.is_none()
            && let Some(Some(c)) = self.class.last()
            && self.cands.contains_key(c)
        {
            self.bad.insert(*c);
        }
        // The children's places.
        match &e.kind {
            // `new C(x)`: the call is the construction.
            ExprKind::Unary {
                op: UnaryOp::New,
                operand,
                ..
            } => {
                if let Some(h) = here {
                    self.allow(operand, h);
                }
            }
            ExprKind::Paren(x) => {
                if let Some(h) = here {
                    self.allow(x, h);
                }
            }
            ExprKind::Ternary {
                then, otherwise, ..
            } => {
                if let Some(h) = here {
                    self.allow(then, h.clone());
                    self.allow(otherwise, h);
                }
            }
            ExprKind::Array(xs) => {
                if let Some(Accepts::Class(c)) = here {
                    for x in xs {
                        self.allow(x, Accepts::Class(c));
                    }
                }
            }
            ExprKind::Member {
                object,
                name,
                optional,
            } => {
                // A receiver: a member of its class.
                let receiver = self.types(object);
                let members_ok = receiver
                    .iter()
                    .all(|c| self.cands[c].members.contains(&name.name));
                let instance = self
                    .a
                    .types
                    .get(&NodeId::of(&**object))
                    .is_some_and(|t| !matches!(t, Type::Array(_)));
                if !*optional && members_ok && instance {
                    self.allow(object, Accepts::All);
                }
            }
            ExprKind::Index { target, .. } => {
                if let Some(t) = self.a.types.get(&NodeId::of(&**target))
                    && matches!(t, Type::Array(_))
                    && let Some(c) = exact(t)
                {
                    self.allow(target, Accepts::Class(c));
                }
            }
            ExprKind::Binary {
                op: BinaryOp::Assign,
                left,
                right,
                ..
            } => {
                let t = match self.a.bindings.get(&NodeId::of(&**left)) {
                    Some(Binding::Local(v)) => self.a.vars[*v]
                        .declared
                        .clone()
                        .or_else(|| self.locals.get(v).cloned()),
                    _ => match &left.kind {
                        ExprKind::Member { .. } | ExprKind::Index { .. } => {
                            self.a.types.get(&NodeId::of(&**left)).cloned()
                        }
                        _ => None,
                    },
                };
                self.store(right, t.as_ref());
                // The target is a place, not a value read.
                self.allow(left, Accepts::All);
            }
            ExprKind::Binary {
                op: BinaryOp::Eq | BinaryOp::Ne,
                left,
                right,
                ..
            } => {
                if matches!(right.kind, ExprKind::Null) {
                    self.allow(left, Accepts::All);
                }
                if matches!(left.kind, ExprKind::Null) {
                    self.allow(right, Accepts::All);
                }
            }
            ExprKind::Call { callee, args } => {
                let system = match self.a.bindings.get(&NodeId::of(&**callee)) {
                    Some(Binding::System(f)) => Some(f.clone()),
                    _ => None,
                };
                match (system.as_deref(), args.as_slice()) {
                    (Some("push"), [arr, x]) => {
                        if let Some(t) = self.a.types.get(&NodeId::of(arr))
                            && matches!(t, Type::Array(_))
                            && let Some(c) = exact(t)
                        {
                            self.allow(arr, Accepts::Class(c));
                            self.allow(x, Accepts::Class(c));
                        }
                    }
                    (Some("count"), [arr]) => {
                        if let Some(t) = self.a.types.get(&NodeId::of(arr))
                            && matches!(t, Type::Array(_))
                            && let Some(c) = exact(t)
                        {
                            self.allow(arr, Accepts::Class(c));
                        }
                    }
                    (Some(_), _) => {}
                    (None, _) => {
                        for (i, x) in args.iter().enumerate() {
                            let t = self.param_types(callee, i, args.len());
                            self.store(x, t.as_ref());
                        }
                    }
                }
            }
            _ => {}
        }
        // Writes of a candidate's field (outside its constructor).
        if !self.in_ctor {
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
            if let Some(t) = target {
                let name = match &t.kind {
                    ExprKind::Member { name, .. } => Some(name.name.as_str()),
                    ExprKind::Ident(n) => match self.a.bindings.get(&NodeId::of(t)) {
                        Some(Binding::Field(..)) => Some(n.as_str()),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(n) = name {
                    for (c, cand) in self.cands {
                        if cand.field == n {
                            self.bad.insert(*c);
                        }
                    }
                }
            }
        }
        // Lambdas: their returns.
        let lambda = match &e.kind {
            ExprKind::Lambda(l) => self.a.func_nodes.get(&NodeId::of(&**l)).copied(),
            _ => None,
        };
        if let Some(f) = lambda {
            self.funcs.push(f);
        }
        walk_expr(self, e);
        if lambda.is_some() {
            self.funcs.pop();
        }
    }
}
