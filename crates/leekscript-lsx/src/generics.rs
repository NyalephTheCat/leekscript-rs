//! Monomorphised generic functions: `function sum<T>(Array<T> xs, T zero)` gets one copy per
//! type its calls give `T` (`sum_Vec`, `sum_integer`), `T` replaced by that type.
//!
//! In a copy, code depending on `T` is resolved at compile time: `a + b` on `T` values calls
//! the class's `@operator("+")`, `T.zero()` / `new T()` name the class. Only the functions that
//! need it are copied (the body names `T` as a value, or the program overloads operators); the
//! others keep LeekScript's erased generics. A call whose argument types do not determine every
//! type parameter calls the erased original.
//!
//! The copies' types are concrete only while the lsx passes run ([`finish`] erases them back to
//! `any`): a concrete parameter type would make Java check or convert the argument. A copy
//! nothing changed in is dropped for the original.

use std::collections::{HashMap, HashSet};

use leekscript_analysis::{Analysis, Binding, NodeId, Type, analyze_program};
use leekscript_syntax::Span;
use leekscript_syntax::ast::*;

use crate::compile::Error;
use crate::operators::{Classes, infer_locals, table};
use crate::visit::*;

/// Rounds of analysis and copying (copies calling generic functions are copied next round).
const ROUNDS: usize = 8;
/// Most copies of one function.
const MAX_COPIES: usize = 32;

/// The copies made: (copy, original).
#[derive(Default)]
pub struct Copies(Vec<(String, String)>);

/// Monomorphises the generic functions of `program` (spans in `source`).
pub fn run(program: &mut Program, source: &str) -> (Vec<Error>, Copies) {
    let mut errors = Vec::new();
    let mut made = Copies::default();
    let (ops, _) = table(program);
    let operators = !ops.is_empty();
    let generic: HashMap<String, FunctionDecl> = program
        .statements
        .iter()
        .filter_map(|s| match &s.kind {
            StmtKind::Function(f) if !f.type_params.is_empty() && (operators || names_type(f)) => {
                Some((f.name.name.clone(), (**f).clone()))
            }
            _ => None,
        })
        .collect();
    if generic.is_empty() {
        return (errors, made);
    }
    let mut taken = crate::scalars::words(program);
    // (function, type arguments) → copy name.
    let mut copies: HashMap<(String, Vec<String>), String> = HashMap::new();
    let mut count: HashMap<String, usize> = HashMap::new();
    for _ in 0..ROUNDS {
        let a = analyze_program(program, source, 5, false);
        let locals = infer_locals(program, &a, &ops);
        let mut plan = Plan {
            classes: Classes {
                a: &a,
                locals: &locals,
                operators: &ops,
            },
            generic: &generic,
            calls: Vec::new(),
        };
        walk_program(&mut plan, program);
        if plan.calls.is_empty() {
            break;
        }
        let mut renames: HashMap<NodeId, String> = HashMap::new();
        let mut new = Vec::new();
        for (node, f, args) in plan.calls {
            let key = (f.clone(), args.iter().map(render).collect::<Vec<_>>());
            let name = match copies.get(&key) {
                Some(n) => n.clone(),
                None => {
                    let n = count.entry(f.clone()).or_default();
                    *n += 1;
                    if *n > MAX_COPIES {
                        errors.push(Error::new(
                            format!("generic {f}: more than {MAX_COPIES} copies"),
                            generic[&f].name.span,
                        ));
                        return (errors, made);
                    }
                    let mut name = format!("{f}_{}", key.1.join("_"))
                        .chars()
                        .map(|c| {
                            if c.is_alphanumeric() || c == '_' {
                                c
                            } else {
                                '_'
                            }
                        })
                        .collect::<String>();
                    while !taken.insert(name.clone()) {
                        name.push('_');
                    }
                    copies.insert(key, name.clone());
                    new.push((f.clone(), name.clone(), args));
                    name
                }
            };
            renames.insert(node, name);
        }
        walk_program(&mut Rename { renames }, program);
        for (f, name, args) in new {
            made.0.push((name.clone(), f.clone()));
            let g = &generic[&f];
            let mut copy = g.clone();
            copy.name.name = name;
            let subst: HashMap<String, TypeExpr> = copy
                .type_params
                .drain(..)
                .map(|t| t.name)
                .zip(args)
                .collect();
            let mut s = Subst {
                subst: &subst,
                errors: &mut errors,
            };
            for p in &mut copy.params {
                s.visit_param(p);
            }
            if let Some(ReturnSpec::Type(t)) = &mut copy.ret {
                s.visit_type(t);
            }
            s.visit_block(&mut copy.body);
            let at = program
                .statements
                .iter()
                .position(|s| matches!(&s.kind, StmtKind::Function(h) if h.name.name == f))
                .map_or(program.statements.len(), |k| k + 1);
            let span = program
                .statements
                .get(at - 1)
                .map_or(g.name.span, |s| s.span);
            program.statements.insert(
                at,
                Stmt {
                    kind: StmtKind::Function(Box::new(copy)),
                    span,
                },
            );
        }
        if !errors.is_empty() {
            break;
        }
    }
    (errors, made)
}

/// Whether `t` is a substituted type (its span is inverted).
fn marked(t: &TypeExpr) -> bool {
    t.span.start > t.span.end
}

/// Erases the substituted types of the copies (after the passes using them), and drops the
/// copies identical to their erased original.
pub fn finish(program: &mut Program, copies: Copies) -> Vec<Error> {
    let errors = unresolved(program);
    if copies.0.is_empty() {
        return errors;
    }
    struct Erase;
    impl VisitMut for Erase {
        fn visit_type(&mut self, t: &mut TypeExpr) {
            if marked(t) {
                *t = TypeExpr {
                    kind: TypeKind::Named("any".into()),
                    span: Span {
                        start: t.span.end,
                        end: t.span.start,
                    },
                };
                return;
            }
            erase_inner(self, t);
        }
    }
    fn erase_inner(v: &mut Erase, t: &mut TypeExpr) {
        match &mut t.kind {
            TypeKind::Array(Some(x)) | TypeKind::Set(Some(x)) | TypeKind::Nullable(x) => {
                v.visit_type(x)
            }
            TypeKind::Map(Some((k, w))) => {
                v.visit_type(k);
                v.visit_type(w);
            }
            TypeKind::Function { params, ret, .. } => {
                params.iter_mut().for_each(|p| v.visit_type(p));
                if let Some(r) = ret {
                    v.visit_type(r);
                }
            }
            TypeKind::Generic { args, .. } | TypeKind::Union(args) => {
                args.iter_mut().for_each(|a| v.visit_type(a));
            }
            _ => {}
        }
    }
    let names: HashSet<&str> = copies.0.iter().map(|(c, _)| c.as_str()).collect();
    let mut originals: HashMap<String, FunctionDecl> = HashMap::new();
    for s in &mut program.statements {
        if let StmtKind::Function(f) = &mut s.kind {
            if names.contains(f.name.name.as_str()) {
                let mut g = StmtKind::Function(f.clone());
                let mut st = Stmt {
                    kind: std::mem::replace(&mut g, StmtKind::Empty),
                    span: s.span,
                };
                walk_stmt(&mut Erase, &mut st);
                s.kind = st.kind;
            } else if !f.type_params.is_empty() {
                originals.insert(f.name.name.clone(), (**f).clone());
            }
        }
    }
    // Copies equal to their original with its type parameters erased.
    let mut same: HashMap<String, String> = HashMap::new();
    for (copy, original) in &copies.0 {
        let Some(o) = originals.get(original) else {
            continue;
        };
        if names_type(o) {
            continue;
        }
        let mut reference = o.clone();
        let subst: HashMap<String, TypeExpr> = reference
            .type_params
            .drain(..)
            .map(|t| {
                (
                    t.name,
                    TypeExpr {
                        kind: TypeKind::Named("any".into()),
                        span: Span::new(0, 0),
                    },
                )
            })
            .collect();
        let mut errors = Vec::new();
        let mut sub = Subst {
            subst: &subst,
            errors: &mut errors,
        };
        let mut st = Stmt {
            kind: StmtKind::Function(Box::new(reference)),
            span: Span::new(0, 0),
        };
        walk_stmt(&mut sub, &mut st);
        walk_stmt(&mut Erase, &mut st);
        let StmtKind::Function(reference) = st.kind else {
            unreachable!()
        };
        let equal = program.statements.iter().any(|s| {
            matches!(&s.kind, StmtKind::Function(f) if f.name.name == *copy
                && f.params == reference.params
                && f.ret == reference.ret
                && f.body == reference.body)
        });
        if equal {
            same.insert(copy.clone(), original.clone());
        }
    }
    if same.is_empty() {
        return errors;
    }
    program
        .statements
        .retain(|s| !matches!(&s.kind, StmtKind::Function(f) if same.contains_key(&f.name.name)));
    struct Back<'a>(&'a HashMap<String, String>);
    impl VisitMut for Back<'_> {
        fn visit_expr(&mut self, e: &mut Expr) {
            if let ExprKind::Ident(n) = &e.kind
                && let Some(o) = self.0.get(n)
            {
                e.kind = ExprKind::Ident(o.clone());
            }
            walk_expr(self, e);
        }
    }
    walk_program(&mut Back(&same), program);
    errors
}

/// Removes the generic functions naming a type parameter as a value (they have no erased
/// form); a use left is an error.
fn unresolved(program: &mut Program) -> Vec<Error> {
    let mut gone = HashSet::new();
    program.statements.retain(|s| match &s.kind {
        StmtKind::Function(f) if !f.type_params.is_empty() && names_type(f) => {
            gone.insert(f.name.name.clone());
            false
        }
        _ => true,
    });
    if gone.is_empty() {
        return Vec::new();
    }
    struct Uses<'a> {
        gone: &'a HashSet<String>,
        errors: Vec<Error>,
    }
    impl VisitMut for Uses<'_> {
        fn visit_expr(&mut self, e: &mut Expr) {
            if let ExprKind::Ident(n) = &e.kind
                && self.gone.contains(n)
            {
                self.errors.push(Error::new(
                    format!(
                        "generic {n} uses its type parameters as values: the argument types \
                         of this call must determine them"
                    ),
                    e.span,
                ));
            }
            walk_expr(self, e);
        }
    }
    let mut uses = Uses {
        gone: &gone,
        errors: Vec::new(),
    };
    walk_program(&mut uses, program);
    uses.errors
}

/// Whether `f`'s body names one of its type parameters as a value (`T.zero()`, `new T()`).
fn names_type(f: &FunctionDecl) -> bool {
    struct Find<'a> {
        params: HashSet<&'a str>,
        found: bool,
    }
    impl VisitMut for Find<'_> {
        fn visit_expr(&mut self, e: &mut Expr) {
            if let ExprKind::Ident(n) = &e.kind
                && self.params.contains(n.as_str())
            {
                self.found = true;
            }
            walk_expr(self, e);
        }
    }
    let mut body = f.body.clone();
    let mut find = Find {
        params: f.type_params.iter().map(|t| t.name.as_str()).collect(),
        found: false,
    };
    find.visit_block(&mut body);
    find.found
}

/// The LeekScript type of a value of static type `t` (`None`: not a concrete type).
fn concrete(a: &Analysis, t: &Type) -> Option<TypeExpr> {
    let span = Span::new(0, 0);
    let named = |n: &str| {
        Some(TypeExpr {
            kind: TypeKind::Named(n.into()),
            span,
        })
    };
    let boxed = |t: &Type| concrete(a, t).map(Box::new);
    match t {
        Type::Bool => named("boolean"),
        Type::Int => named("integer"),
        Type::Real => named("real"),
        Type::Big => named("big_integer"),
        Type::Str => named("string"),
        Type::Instance(c) => named(&a.classes.get(*c)?.name),
        Type::Array(x) => Some(TypeExpr {
            kind: TypeKind::Array(Some(boxed(x)?)),
            span,
        }),
        Type::Set(x) => Some(TypeExpr {
            kind: TypeKind::Set(Some(boxed(x)?)),
            span,
        }),
        Type::Map(k, v) => Some(TypeExpr {
            kind: TypeKind::Map(Some((boxed(k)?, boxed(v)?))),
            span,
        }),
        _ => None,
    }
}

/// A type as text (its identity).
fn render(t: &TypeExpr) -> String {
    match &t.kind {
        TypeKind::Named(n) => n.clone(),
        TypeKind::Array(Some(x)) => format!("Array<{}>", render(x)),
        TypeKind::Set(Some(x)) => format!("Set<{}>", render(x)),
        TypeKind::Map(Some((k, v))) => format!("Map<{}, {}>", render(k), render(v)),
        TypeKind::Array(None) => "Array".into(),
        TypeKind::Set(None) => "Set".into(),
        TypeKind::Map(None) => "Map".into(),
        other => format!("{other:?}"),
    }
}

struct Plan<'a> {
    classes: Classes<'a>,
    generic: &'a HashMap<String, FunctionDecl>,
    /// Call (its callee node) → function and type arguments.
    calls: Vec<(NodeId, String, Vec<TypeExpr>)>,
}

impl Plan<'_> {
    fn type_of(&self, e: &Expr) -> Option<TypeExpr> {
        concrete(self.classes.a, &self.classes.type_of(e)?)
    }
}

impl VisitMut for Plan<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        let ExprKind::Call { callee, args } = &e.kind else {
            return;
        };
        let ExprKind::Ident(name) = &callee.kind else {
            return;
        };
        let Some(f) = self.generic.get(name) else {
            return;
        };
        if !matches!(
            self.classes.a.bindings.get(&NodeId::of(&**callee)),
            Some(Binding::Function(_))
        ) {
            return;
        }
        let mut bound: HashMap<String, Option<TypeExpr>> = f
            .type_params
            .iter()
            .map(|t| (t.name.clone(), None))
            .collect();
        for (p, arg) in f.params.iter().zip(args) {
            let (Some(pattern), Some(value)) = (&p.ty, self.type_of(arg)) else {
                continue;
            };
            if !unify_params(pattern, &value, &mut bound) {
                return;
            }
        }
        let Some(types) = f
            .type_params
            .iter()
            .map(|t| bound.get(&t.name).cloned().flatten())
            .collect::<Option<Vec<_>>>()
        else {
            return;
        };
        self.calls
            .push((NodeId::of(&**callee), name.clone(), types));
    }
}

/// [`unify`] over the bindings of a call (`None`: not bound yet).
fn unify_params(
    pattern: &TypeExpr,
    value: &TypeExpr,
    bound: &mut HashMap<String, Option<TypeExpr>>,
) -> bool {
    match (&pattern.kind, &value.kind) {
        (TypeKind::Named(n), _) if bound.contains_key(n) => match &bound[n] {
            Some(b) => render(b) == render(value),
            None => {
                bound.insert(n.clone(), Some(value.clone()));
                true
            }
        },
        (TypeKind::Array(Some(p)), TypeKind::Array(Some(v)))
        | (TypeKind::Set(Some(p)), TypeKind::Set(Some(v))) => unify_params(p, v, bound),
        (TypeKind::Map(Some((pk, pv))), TypeKind::Map(Some((vk, vv)))) => {
            unify_params(pk, vk, bound) && unify_params(pv, vv, bound)
        }
        _ => true,
    }
}

struct Rename {
    renames: HashMap<NodeId, String>,
}

impl VisitMut for Rename {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let Some(n) = self.renames.remove(&NodeId::of(e)) {
            e.kind = ExprKind::Ident(n);
        }
        walk_expr(self, e);
    }
}

/// Replaces the type parameters in a copy.
struct Subst<'a> {
    subst: &'a HashMap<String, TypeExpr>,
    errors: &'a mut Vec<Error>,
}

impl Subst<'_> {
    fn ty(&self, t: &mut TypeExpr) {
        match &mut t.kind {
            TypeKind::Named(n) => {
                if let Some(c) = self.subst.get(n) {
                    // Marked (an inverted span) for `finish`.
                    *t = TypeExpr {
                        kind: c.kind.clone(),
                        span: Span {
                            start: t.span.end,
                            end: t.span.start,
                        },
                    };
                }
            }
            TypeKind::Array(Some(x)) | TypeKind::Set(Some(x)) | TypeKind::Nullable(x) => self.ty(x),
            TypeKind::Map(Some((k, v))) => {
                self.ty(k);
                self.ty(v);
            }
            TypeKind::Function { params, ret, .. } => {
                params.iter_mut().for_each(|p| self.ty(p));
                if let Some(r) = ret {
                    self.ty(r);
                }
            }
            TypeKind::Generic { args, .. } | TypeKind::Union(args) => {
                args.iter_mut().for_each(|a| self.ty(a));
            }
            _ => {}
        }
    }
}

impl VisitMut for Subst<'_> {
    fn visit_type(&mut self, t: &mut TypeExpr) {
        self.ty(t);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &e.kind
            && let Some(t) = self.subst.get(n)
        {
            match &t.kind {
                TypeKind::Named(c) if c.chars().next().is_some_and(char::is_uppercase) => {
                    e.kind = ExprKind::Ident(c.clone());
                }
                _ => self.errors.push(Error::new(
                    format!("{n} is {} here: not a class", render(t)),
                    e.span,
                )),
            }
        }
        walk_expr(self, e);
    }
}
