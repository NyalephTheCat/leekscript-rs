//! Types inferred and declared: an untyped local (`var x = …`) whose every value is an instance
//! of one class, or a `big_integer`, is declared with that type.
//!
//! * Instances (`C x`, or `C? x` when a value may be null): the optimiser then inlines the
//!   methods called on the local (it needs the receiver's class), and a typed local costs
//!   nothing (leekwars-bloom `docs/bench.md` Q2).
//! * `big_integer` (never null): v4 computes `|`, `&`, `^`, `<<` and `>>` on big integers right
//!   only when an operand is statically one; the declaration makes the local's uses so.
//!
//! Other scalars stay untyped: a typed `integer` costs the same as `var` and changes how the
//! local converts in typed contexts (`integer i = x` with `x` a boolean compiles only untyped,
//! a nullable typed map read gives null where `var` gives 0, enum constants are not integers in
//! v5).
//!
//! Not identical in one respect: an error inside a method called on an untyped receiver is
//! caught by the call (null, and the error's operations), while a typed receiver's call lets it
//! end the turn. The two differ only once the AI has logged an error.
//!
//! Left untyped: annotated declarations (`@unused var x` must stay `var`), classes with a
//! built-in ancestor (`class A extends Array`: `new A()` makes an array, not an `A`), enums,
//! locals assigned by a loop header (`for (x in …)`, `for (x = …; …)` without `var`), locals a
//! compound assignment could change the type of (`b /= 2`), locals taken by reference, and
//! locals a private or protected method is called on (typed, the call would not compile).

use std::collections::{HashMap, HashSet};

use leekscript_analysis::{
    Analysis, Binding, ClassId, FuncInfo, NodeId, Type, VarId, analyze_program,
};
use leekscript_syntax::Span;
use leekscript_syntax::ast::*;

use crate::operators::{Classes, infer_locals, table};
use crate::visit::*;

/// Whether instances of `c` are plain user objects (no built-in ancestor, not an enum).
fn plain_class(a: &Analysis, c: ClassId) -> bool {
    let mut k = Some(c);
    while let Some(id) = k {
        let Some(info) = a.classes.get(id) else {
            return false;
        };
        if info.builtin_parent.is_some() || info.enum_info.is_some() {
            return false;
        }
        k = info.parent;
    }
    true
}

/// The declaration of `t` the pass may write (`None`: leave the local untyped).
fn type_expr(a: &Analysis, t: &Type, nullable: bool, span: Span) -> Option<TypeExpr> {
    let name = match t {
        Type::Big if !nullable => "big_integer".to_string(),
        Type::Instance(c) if plain_class(a, *c) => a.classes.get(*c)?.name.clone(),
        _ => return None,
    };
    let named = TypeExpr {
        kind: TypeKind::Named(name),
        span,
    };
    Some(if nullable {
        TypeExpr {
            kind: TypeKind::Nullable(Box::new(named)),
            span,
        }
    } else {
        named
    })
}

/// Whether `e` is never null: literals, operators, constructions, and calls of user functions
/// (or methods) declared to return a non-null type. Anything else (reads of variables,
/// elements and fields, `match`es without a default arm, system calls) may be.
fn sure(a: &Analysis, e: &Expr) -> bool {
    let admits = |t: &Type| match t {
        Type::Null => true,
        Type::Union(xs) => xs.contains(&Type::Null),
        _ => false,
    };
    let non_null = |f: &FuncInfo| f.ret_declared && !admits(&f.ret) && f.ret != Type::Any;
    match &e.kind {
        ExprKind::Number(_) | ExprKind::String(_) | ExprKind::Template(_) | ExprKind::Bool(_) => {
            true
        }
        ExprKind::Paren(x) => sure(a, x),
        ExprKind::Ternary {
            then, otherwise, ..
        } => sure(a, then) && sure(a, otherwise),
        ExprKind::Binary {
            op: BinaryOp::Assign | BinaryOp::Coalesce,
            right,
            ..
        } => sure(a, right),
        ExprKind::Binary { op, .. } => !op.is_assignment(),
        ExprKind::Unary {
            op: UnaryOp::Ref, ..
        } => false,
        ExprKind::Unary { .. } => true,
        ExprKind::Call { callee, .. } => {
            match (&callee.kind, a.bindings.get(&NodeId::of(&**callee))) {
                (_, Some(Binding::Function(f))) => a.funcs.get(*f).is_some_and(non_null),
                // A method: every method of that name (in any class) is declared non-null.
                (ExprKind::Member { name, .. }, _) => {
                    let mut ms = a
                        .classes
                        .iter()
                        .flat_map(|c| &c.methods)
                        .filter(|m| m.name == name.name)
                        .peekable();
                    ms.peek().is_some() && ms.all(|m| a.funcs.get(m.func).is_some_and(non_null))
                }
                _ => false,
            }
        }
        _ => false,
    }
}

/// What disqualifies locals, and which may be null.
struct Scan<'a> {
    classes: &'a Classes<'a>,
    /// Updated in a way their type may not survive, or taken by reference.
    bad: HashSet<VarId>,
    /// Given a value that may be null (or declared without a value).
    unsure: HashSet<VarId>,
    /// Names assigned by loop headers without a declaration.
    loop_names: HashSet<String>,
}

impl Scan<'_> {
    fn local(&self, e: &Expr) -> Option<VarId> {
        match self.classes.a.bindings.get(&NodeId::of(e)) {
            Some(Binding::Local(v)) => Some(*v),
            _ => None,
        }
    }
}

impl VisitMut for Scan<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &s.kind {
            StmtKind::Var(d) => {
                for i in &d.items {
                    if let Some(&v) = self.classes.a.decls.get(&NodeId::of(i))
                        && !i.init.as_ref().is_some_and(|e| sure(self.classes.a, e))
                    {
                        self.unsure.insert(v);
                    }
                }
            }
            StmtKind::For(f) if matches!(f.binding.decl, ForDecl::None) => {
                self.loop_names.insert(f.binding.name.name.clone());
            }
            StmtKind::ForIn(f) => {
                for b in f.key.iter().chain([&f.value]) {
                    if matches!(b.decl, ForDecl::None) {
                        self.loop_names.insert(b.name.name.clone());
                    }
                }
            }
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        match &e.kind {
            ExprKind::Binary {
                op: BinaryOp::Assign,
                left,
                right,
                ..
            } => {
                if let Some(v) = self.local(left)
                    && !sure(self.classes.a, right)
                {
                    self.unsure.insert(v);
                }
            }
            ExprKind::Binary {
                op, left, right, ..
            } if op.is_assignment() => {
                if let Some(v) = self.local(left) {
                    use BinaryOp::*;
                    let rhs = self.classes.type_of(right);
                    // A big integer stays one under integer or big integer operands (but `/`).
                    let keeps = matches!(
                        (self.classes.locals.get(&v), op, rhs.as_ref()),
                        (
                            Some(Type::Big),
                            AddAssign
                                | SubAssign
                                | MulAssign
                                | ModAssign
                                | BitAndAssign
                                | BitOrAssign
                                | BitXorAssign
                                | ShlAssign
                                | ShrAssign,
                            Some(Type::Int | Type::Big)
                        )
                    );
                    if !keeps {
                        self.bad.insert(v);
                    }
                }
            }
            // `x.m()` with `m` private or protected (in some class): typed, the call
            // would not compile.
            ExprKind::Call { callee, .. } => {
                if let ExprKind::Member { object, name, .. } = &callee.kind
                    && let Some(v) = self.local(object)
                    && self.classes.a.classes.iter().any(|c| {
                        c.methods
                            .iter()
                            .any(|m| m.name == name.name && m.access != Access::Public)
                    })
                {
                    self.bad.insert(v);
                }
            }
            ExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::Ref,
                operand,
                ..
            }
            | ExprKind::Postfix { operand, .. } => {
                if let Some(v) = self.local(operand) {
                    self.bad.insert(v);
                }
            }
            _ => {}
        }
        walk_expr(self, e);
    }
}

struct Declare<'a> {
    a: &'a Analysis,
    types: &'a HashMap<VarId, Type>,
    scan: &'a Scan<'a>,
    count: usize,
}

impl VisitMut for Declare<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Var(d) = &mut s.kind
            && let DeclKind::Var(span) = d.kind
            && d.annotations.is_empty()
        {
            let mut common: Option<&Type> = None;
            let mut ok = !d.items.is_empty();
            let mut null = false;
            for i in &d.items {
                let v = self.a.decls.get(&NodeId::of(i));
                let t = v
                    .filter(|v| !self.scan.bad.contains(v))
                    .filter(|_| !self.scan.loop_names.contains(&i.name.name))
                    .and_then(|v| self.types.get(v));
                null |= v.is_some_and(|v| self.scan.unsure.contains(v));
                match (t, common) {
                    (Some(t), None) => common = Some(t),
                    (Some(t), Some(c)) if t == c => {}
                    _ => ok = false,
                }
            }
            if ok
                && let Some(t) = common
                && let Some(te) = type_expr(self.a, t, null, span)
            {
                d.kind = DeclKind::Typed(te);
                self.count += 1;
            }
        }
        walk_stmt(self, s);
    }
}

/// Declares the inferred types of `program`'s untyped locals; returns how many declarations.
pub fn declare(program: &mut Program, source: &str) -> usize {
    let a = analyze_program(program, source, 5, false);
    let (ops, _) = table(program);
    let types = infer_locals(program, &a, &ops);
    let classes = Classes {
        a: &a,
        locals: &types,
        operators: &ops,
    };
    let mut scan = Scan {
        classes: &classes,
        bad: HashSet::new(),
        unsure: HashSet::new(),
        loop_names: HashSet::new(),
    };
    walk_program(&mut scan, program);
    let mut d = Declare {
        a: &a,
        types: &types,
        scan: &scan,
        count: 0,
    };
    walk_program(&mut d, program);
    d.count
}
