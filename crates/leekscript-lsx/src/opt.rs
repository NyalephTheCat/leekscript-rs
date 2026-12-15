//! Optimisations: rewrites that keep what a program computes and charge fewer operations.
//!
//! Every rewrite is decided from the static types of the analysis (`leekscript-analysis`) of
//! the program being emitted, then applied; rounds repeat (re-analysing) while something
//! changes, so inlined code is optimised in turn. Costs are those of the operations spec
//! (`docs/spec/operations.md`); each rewrite states what it saves.
//!
//! | Rewrite | Saves |
//! |---|---|
//! | calls of small functions and methods inlined ([`MAX_INLINE_NODES`]) | 1 per call |
//! | `x != null` → `x` in conditions, `x` an instance of a class with fields | 1 |
//! | `x = x op y` → `x op= y` on numbers | 1 (2 on a field or element) |
//! | `x / 2ᵏ` → `x * 2⁻ᵏ` on numbers (exact) | 3 |
//! | literal initialisers dropped where the first use assigns, single-use locals forwarded ([`crate::locals`]) | 1 each |
//!
//! **Inlining.** A function, static method or instance method whose body is one
//! `return expression` is inlined at calls resolved statically: a named function, `C.m(…)`,
//! and `o.m(…)` where `o` (a variable or `this`) is statically an instance of a class whose
//! hierarchy defines `m` once (no override below). Implicit fields of the body become
//! `o.field`; parameters are replaced by the arguments when the meaning is kept: typed
//! parameters and results only with arguments and bodies of exactly that type (no
//! conversion), variables and literals any number of times, other arguments (free of side
//! effects) once and in order. Bodies with lambdas, `super`, `class` or implicit method
//! calls, and calls where a name of the body would be captured by the caller's locals or
//! class members, are not inlined.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use leekscript_analysis::{Analysis, Binding, ClassId, FuncId, NodeId, Type, analyze_program};
use leekscript_syntax::ast::*;
use leekscript_syntax::{Program, Span, Version};

use crate::visit::{VisitMut, walk_expr, walk_member, walk_program, walk_stmt};

/// Rounds of analysis and rewriting at most.
pub const MAX_ROUNDS: usize = 6;
/// Largest body (expression nodes) inlined.
pub const MAX_INLINE_NODES: usize = 40;

/// What the optimiser rewrote.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    /// Calls inlined.
    pub inlined: usize,
    /// `!= null` tests removed.
    pub null_tests: usize,
    /// Assignments made compound.
    pub compound: usize,
    /// Divisions by powers of two made multiplications.
    pub halvings: usize,
    /// Classes whose constructor assignments became field initialisers ([`crate::ctor`]).
    pub constructors: usize,
    /// `clone(instance)` calls made copies through field initialisers ([`crate::copy`]).
    pub copies: usize,
    /// Values cached in locals, out of loops and across statements ([`crate::hoist`]).
    pub hoisted: usize,
    /// Copies of functions specialised for literal arguments ([`crate::specialise`]).
    pub specialised: usize,
    /// Untyped locals given their inferred types ([`crate::types`]).
    pub typed: usize,
    /// Idioms rewritten ([`crate::patterns`]).
    pub patterns: usize,
    /// Constants propagated and expressions folded ([`crate::fold`]).
    pub folded: usize,
    /// Integer products by powers of two made shifts.
    pub shifts: usize,
    /// `match` statements made switches ([`crate::dispatch`]).
    pub dispatched: usize,
    /// Declarations removed as unreachable ([`crate::shake`]).
    pub shaken: usize,
    /// Single-instance classes made static ([`crate::singleton`]).
    pub singletons: usize,
    /// Arrays split into variables ([`crate::scalars`]).
    pub scalars: usize,
    /// Functions returning tuples through globals ([`crate::tuples`]).
    pub tuples: usize,
    /// Destructuring temporaries forwarded to their copies ([`crate::forward`]).
    pub forwarded: usize,
    /// Declarations sunk to their first assignment, single-use locals forwarded
    /// ([`crate::locals`]).
    pub locals: usize,
}

/// Optimises `program` (the text its spans index is `source`) for `version`, run in
/// strict mode or not.
///
/// In strict mode static types are inferred and change what runs (a variable initialised
/// with an integer is an integer variable): rewrites keep every expression's static type.
pub fn optimize(program: &mut Program, source: &str, version: Version, strict: bool) -> Stats {
    let mut stats = Stats {
        singletons: crate::singleton::run(program),
        ..Stats::default()
    };
    // Copies first: inlining may then work on the generated methods.
    let a = analyze_program(program, source, version.number(), strict);
    stats.constructors = crate::ctor::run(program, &a);
    let a = if stats.constructors > 0 {
        analyze_program(program, source, version.number(), strict)
    } else {
        a
    };
    stats.copies = crate::copy::run(program, &a);
    for _ in 0..MAX_ROUNDS {
        let a = analyze_program(program, source, version.number(), strict);
        let templates = templates(program, &a);
        let mut p = Planner::new(&a, &templates);
        p.strict = strict;
        walk_program(&mut p, program);
        if p.plan.is_empty() {
            break;
        }
        for r in p.plan.values() {
            match r {
                Rewrite::Inline(..) => stats.inlined += 1,
                Rewrite::Operand(_) => stats.null_tests += 1,
                Rewrite::Compound(_) => stats.compound += 1,
                Rewrite::MulBy(_) => stats.halvings += 1,
                Rewrite::Shift(..) => stats.shifts += 1,
            }
        }
        let mut ap = Apply { plan: p.plan };
        walk_program(&mut ap, program);
    }
    // Tuple returns: after inlining (an inlined tuple is an array literal, split below).
    stats.tuples = crate::tuples::run(program);
    // Inlining has exposed constant arguments.
    stats.folded = crate::fold::run(program);
    let a = analyze_program(program, source, version.number(), strict);
    stats.patterns = crate::patterns::run(program, &a, version.number() >= 5);
    // Arrays indexed by literals only (unrolled loops) become variables, then fold again.
    let a = analyze_program(program, source, version.number(), strict);
    stats.scalars = crate::scalars::run(program, &a, strict);
    stats.forwarded = crate::forward::run(program);
    stats.locals = crate::locals::run(program);
    if stats.scalars + stats.forwarded + stats.locals > 0 {
        stats.folded += crate::fold::run(program);
    }
    // Last: inlined getters have become field reads.
    let a = analyze_program(program, source, version.number(), strict);
    stats.hoisted = crate::hoist::run(program, &a);
    crate::specialise::remove_unused(program);
    stats.shaken = crate::shake::run(program);
    stats
}

/// An inlinable body.
struct Template {
    params: Vec<String>,
    /// Declared types of the parameters (`None`: untyped).
    param_types: Vec<Option<Type>>,
    /// The expression, implicit members made explicit (`this.f`, `C.s`).
    body: Expr,
    /// Uses of each parameter, in evaluation order.
    uses: Vec<usize>,
    /// Names the body resolves outside itself (globals, functions, classes, library).
    free: HashSet<String>,
    /// Owning class and whether the body reads non-public members.
    owner: Option<ClassId>,
    non_public: bool,
    /// Static type of the expression.
    body_type: Type,
    /// A statement body (`{ this.f = e; }`): inlined only where the call is a statement.
    statement: bool,
}

enum Rewrite {
    /// Inline the call; `true`: an instance method (the receiver replaces `this`).
    Inline(Rc<Template>, bool),
    /// Replace the binary expression by its left (`true`) or right operand.
    Operand(bool),
    /// Make the assignment compound with this operator.
    Compound(BinaryOp),
    /// Replace the division by a multiplication by this factor.
    MulBy(f64),
    /// `x * 2ᵏ`, `2ᵏ * x`, `x *= 2ᵏ` on integers → `x << k`, `x <<= k` (bench Q8: `<<` costs
    /// 1, `*` 2); `true` when the power is the left operand.
    Shift(u32, bool),
}

// ---------------------------------------------------------------------------------------------
// Templates

fn templates(program: &Program, a: &Analysis) -> HashMap<FuncId, Rc<Template>> {
    let mut out = HashMap::new();
    for s in &program.statements {
        match &s.kind {
            StmtKind::Function(f) => {
                if let Some(&fid) = a.func_nodes.get(&NodeId::of(&**f))
                    && let Some(t) = template(a, fid, &f.params, &f.body, None)
                {
                    out.insert(fid, Rc::new(t));
                }
            }
            StmtKind::Class(c) => {
                let Some(&cid) = a.class_names.get(&c.name.name) else {
                    continue;
                };
                for m in &c.members {
                    if let MemberKind::Method { params, body, .. } = &m.kind
                        && let Some(&fid) = a.func_nodes.get(&NodeId::of(m))
                        && let Some(mut t) = template(a, fid, params, body, Some(cid))
                    {
                        // A private or protected method: inlined in its class only (a call
                        // from outside is an error).
                        let info = &a.classes[cid];
                        t.non_public |= info
                            .methods
                            .iter()
                            .chain(&info.static_methods)
                            .any(|mi| mi.func == fid && mi.access != Access::Public);
                        out.insert(fid, Rc::new(t));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn template(
    a: &Analysis,
    fid: FuncId,
    params: &[Param],
    body: &Block,
    owner: Option<ClassId>,
) -> Option<Template> {
    if params
        .iter()
        .any(|p| p.default.is_some() || p.reference.is_some())
    {
        return None;
    }
    let (e, statement) = match body.statements.as_slice() {
        [
            Stmt {
                kind:
                    StmtKind::Return(ReturnStmt {
                        optional: false,
                        value: Some(e),
                    }),
                ..
            },
        ] => (e, false),
        [
            Stmt {
                kind: StmtKind::Expr(e),
                ..
            },
        ] => (e, true),
        _ => return None,
    };
    let info = &a.funcs[fid];
    if !statement && info.ret_declared && a.types.get(&NodeId::of(e)) != Some(&info.ret) {
        return None;
    }
    let param_vars: Vec<usize> = info.params.clone();
    let names: Vec<String> = params.iter().map(|p| p.name.name.clone()).collect();
    let mut b = TemplateBuilder {
        a,
        owner,
        param_vars: &param_vars,
        ok: true,
        free: HashSet::new(),
        non_public: false,
        nodes: 0,
        own_name: info.name.clone(),
    };
    let body = if statement {
        b.rewrite_statement(e)
    } else {
        b.rewrite(e)
    };
    if !b.ok || b.nodes > MAX_INLINE_NODES {
        return None;
    }
    let mut uses = Vec::new();
    param_uses(&body, &names, &mut uses);
    Some(Template {
        param_types: param_vars
            .iter()
            .map(|&v| a.vars[v].declared.clone())
            .collect(),
        params: names,
        body,
        uses,
        free: b.free,
        owner,
        non_public: b.non_public,
        body_type: a.types.get(&NodeId::of(e)).cloned().unwrap_or(Type::Any),
        statement,
    })
}

struct TemplateBuilder<'a> {
    a: &'a Analysis,
    owner: Option<ClassId>,
    param_vars: &'a [usize],
    ok: bool,
    free: HashSet<String>,
    non_public: bool,
    nodes: usize,
    own_name: String,
}

impl TemplateBuilder<'_> {
    /// A copy of `e` with implicit members explicit; clears `ok` on anything not inlinable.
    fn rewrite(&mut self, e: &Expr) -> Expr {
        let mut out = e.clone();
        self.fix(e, &mut out);
        out
    }

    /// A statement body's expression: as [`Self::rewrite`], with one assignment allowed at
    /// the root, into a field (`this.f = …`, `f op= …`, `C.s = …`): not into a local, which
    /// inlined would be the caller's variable.
    fn rewrite_statement(&mut self, e: &Expr) -> Expr {
        let mut out = e.clone();
        match (&e.kind, &mut out.kind) {
            (
                ExprKind::Binary {
                    op, left, right, ..
                },
                ExprKind::Binary {
                    left: dl,
                    right: dr,
                    ..
                },
            ) if is_assign(*op) => {
                let field = match &left.kind {
                    ExprKind::Member { .. } => true,
                    ExprKind::Ident(_) => matches!(
                        self.a.bindings.get(&NodeId::of(&**left)),
                        Some(Binding::Field(..) | Binding::StaticField(..))
                    ),
                    _ => false,
                };
                if !field {
                    self.ok = false;
                }
                self.nodes += 1;
                self.fix(left, dl);
                self.fix(right, dr);
            }
            _ => self.fix(e, &mut out),
        }
        out
    }

    /// `src` is the analysed node, `dst` its copy (same shape).
    fn fix(&mut self, src: &Expr, dst: &mut Expr) {
        self.nodes += 1;
        match (&src.kind, &mut dst.kind) {
            (ExprKind::Ident(name), _) => match self.a.bindings.get(&NodeId::of(src)) {
                Some(Binding::Local(v)) if self.param_vars.contains(v) => {}
                Some(Binding::Field(c, f)) => {
                    self.check_access(*c, f);
                    dst.kind = ExprKind::Member {
                        object: Box::new(Expr {
                            kind: ExprKind::This,
                            span: src.span,
                        }),
                        name: Ident {
                            name: f.clone(),
                            span: src.span,
                        },
                        optional: false,
                    };
                }
                Some(Binding::StaticField(c, f)) => {
                    self.check_access(*c, f);
                    dst.kind = ExprKind::Member {
                        object: Box::new(Expr {
                            kind: ExprKind::Ident(self.a.classes[*c].name.clone()),
                            span: src.span,
                        }),
                        name: Ident {
                            name: f.clone(),
                            span: src.span,
                        },
                        optional: false,
                    };
                    self.free.insert(self.a.classes[*c].name.clone());
                }
                Some(
                    Binding::Global(_)
                    | Binding::Function(_)
                    | Binding::Class(_)
                    | Binding::BuiltinClass(_)
                    | Binding::System(_)
                    | Binding::Constant(_),
                ) => {
                    if *name == self.own_name {
                        self.ok = false; // recursive
                    }
                    self.free.insert(name.clone());
                }
                _ => self.ok = false,
            },
            (ExprKind::Member { object, name, .. }, ExprKind::Member { object: d, .. }) => {
                if matches!(object.kind, ExprKind::This)
                    && let Some(c) = self.owner
                {
                    self.check_access(c, &name.name);
                }
                // `C.member`: visibility depends on the caller; reflection (`C.fields`,
                // `C.methods`, `C.name`…) too.
                if let Some(Binding::Class(c)) = self.a.bindings.get(&NodeId::of(&**object))
                    && !self.check_access(*c, &name.name)
                {
                    self.ok = false;
                }
                if name.name == self.own_name {
                    self.ok = false; // possibly recursive
                }
                self.fix(object, d);
            }
            (ExprKind::This, _) => {
                if self.owner.is_none() {
                    self.ok = false;
                }
            }
            (ExprKind::Number(_) | ExprKind::String(_) | ExprKind::Bool(_) | ExprKind::Null, _) => {
            }
            (ExprKind::Paren(x), ExprKind::Paren(d)) => self.fix(x, d),
            (ExprKind::Unary { op, operand, .. }, ExprKind::Unary { operand: d, .. }) => {
                if matches!(op, UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::Ref) {
                    self.ok = false;
                }
                self.fix(operand, d);
            }
            (ExprKind::Postfix { op, operand, .. }, ExprKind::Postfix { operand: d, .. }) => {
                if !matches!(op, PostfixOp::NonNull) {
                    self.ok = false;
                }
                self.fix(operand, d);
            }
            (
                ExprKind::Binary {
                    op, left, right, ..
                },
                ExprKind::Binary {
                    left: dl,
                    right: dr,
                    ..
                },
            ) => {
                if is_assign(*op) {
                    self.ok = false;
                }
                self.fix(left, dl);
                self.fix(right, dr);
            }
            (
                ExprKind::Ternary {
                    cond,
                    then,
                    otherwise,
                },
                ExprKind::Ternary {
                    cond: dc,
                    then: dt,
                    otherwise: do_,
                },
            ) => {
                self.fix(cond, dc);
                self.fix(then, dt);
                self.fix(otherwise, do_);
            }
            (ExprKind::Cast { expr, .. }, ExprKind::Cast { expr: d, .. }) => self.fix(expr, d),
            (
                ExprKind::Index { target, index, .. },
                ExprKind::Index {
                    target: dt,
                    index: di,
                    ..
                },
            ) => {
                // `C['field']` on a class value: dynamic, visibility-checked access.
                if let Some(Binding::Class(_)) = self.a.bindings.get(&NodeId::of(&**target)) {
                    self.ok = false;
                }
                self.fix(target, dt);
                self.fix(index, di);
            }
            (
                ExprKind::Call { callee, args },
                ExprKind::Call {
                    callee: dc,
                    args: da,
                },
            ) => {
                // `C(…)` / `new C(…)`: constructors' visibility depends on the caller.
                if let Some(Binding::Class(c)) = self.a.bindings.get(&NodeId::of(&**callee))
                    && self.a.classes[*c]
                        .constructors
                        .iter()
                        .any(|m| m.access != Access::Public)
                {
                    self.non_public = true;
                }
                // Implicit method calls (`m()` meaning `this.m()`) cost nothing; made explicit
                // they would cost one: not inlined.
                if let ExprKind::Ident(_) = &callee.kind
                    && matches!(
                        self.a.bindings.get(&NodeId::of(&**callee)),
                        Some(Binding::Method(..))
                    )
                {
                    self.ok = false;
                    return;
                }
                self.fix(callee, dc);
                for (s, d) in args.iter().zip(da.iter_mut()) {
                    self.fix(s, d);
                }
            }
            (ExprKind::Array(xs), ExprKind::Array(ds)) => {
                for (s, d) in xs.iter().zip(ds.iter_mut()) {
                    self.fix(s, d);
                }
            }
            _ => self.ok = false,
        }
    }

    /// Notes a non-public member `name` of `c`'s hierarchy; whether such a member exists.
    fn check_access(&mut self, c: ClassId, name: &str) -> bool {
        let mut k = Some(c);
        while let Some(ci) = k {
            let cl = &self.a.classes[ci];
            if let Some(f) = cl
                .fields
                .iter()
                .chain(cl.static_fields.iter())
                .find(|f| f.name == name)
            {
                if f.access != Access::Public {
                    self.non_public = true;
                }
                return true;
            }
            if let Some(m) = cl
                .methods
                .iter()
                .chain(cl.static_methods.iter())
                .find(|m| m.name == name)
            {
                if m.access != Access::Public {
                    self.non_public = true;
                }
                return true;
            }
            k = cl.parent;
        }
        false
    }
}

fn param_uses(e: &Expr, names: &[String], out: &mut Vec<usize>) {
    struct U<'a>(&'a [String], &'a mut Vec<usize>);
    impl VisitMut for U<'_> {
        fn visit_expr(&mut self, e: &mut Expr) {
            if let ExprKind::Ident(n) = &e.kind
                && let Some(i) = self.0.iter().position(|p| p == n)
            {
                self.1.push(i);
            }
            walk_expr(self, e);
        }
    }
    let mut c = e.clone();
    U(names, out).visit_expr(&mut c);
}

fn is_assign(op: BinaryOp) -> bool {
    use BinaryOp::*;
    matches!(
        op,
        Assign
            | AddAssign
            | SubAssign
            | MulAssign
            | DivAssign
            | IntDivAssign
            | ModAssign
            | PowAssign
            | ShlAssign
            | ShrAssign
            | UShrAssign
            | BitAndAssign
            | BitOrAssign
            | BitXorAssign
            | CoalesceAssign
    )
}

/// A variable, `this` or a literal: evaluating it twice costs and changes nothing.
fn simple(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Ident(_)
        | ExprKind::This
        | ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::Null => true,
        ExprKind::Paren(x) => simple(x),
        _ => false,
    }
}

/// Free of side effects (it may still fail: an error is logged either way).
fn pure(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Call { .. } | ExprKind::Function(_) | ExprKind::Lambda(_) => false,
        ExprKind::Binary {
            op, left, right, ..
        } => !is_assign(*op) && pure(left) && pure(right),
        ExprKind::Unary { op, operand, .. } => {
            !matches!(op, UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::Ref) && pure(operand)
        }
        ExprKind::Postfix { op, operand, .. } => matches!(op, PostfixOp::NonNull) && pure(operand),
        ExprKind::Paren(x) | ExprKind::Cast { expr: x, .. } => pure(x),
        ExprKind::Member { object, .. } => pure(object),
        ExprKind::Index { target, index, .. } => pure(target) && pure(index),
        ExprKind::Ternary {
            cond,
            then,
            otherwise,
        } => pure(cond) && pure(then) && pure(otherwise),
        ExprKind::Array(xs) => xs.iter().all(pure),
        ExprKind::Ident(_)
        | ExprKind::This
        | ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::Null => true,
        _ => false,
    }
}

fn same_place(a: &Expr, b: &Expr) -> bool {
    match (&a.kind, &b.kind) {
        (ExprKind::Ident(x), ExprKind::Ident(y)) => x == y,
        (ExprKind::This, ExprKind::This) => true,
        (
            ExprKind::Member {
                object: o1,
                name: n1,
                optional: false,
            },
            ExprKind::Member {
                object: o2,
                name: n2,
                optional: false,
            },
        ) => n1.name == n2.name && same_place(o1, o2),
        (
            ExprKind::Index {
                target: t1,
                index: i1,
                optional: false,
            },
            ExprKind::Index {
                target: t2,
                index: i2,
                optional: false,
            },
        ) => same_place(t1, t2) && same_value(i1, i2),
        (ExprKind::Paren(x), _) => same_place(x, b),
        (_, ExprKind::Paren(y)) => same_place(a, y),
        _ => false,
    }
}

fn same_value(a: &Expr, b: &Expr) -> bool {
    match (&a.kind, &b.kind) {
        (ExprKind::Number(x), ExprKind::Number(y)) => x.raw == y.raw && x.negative == y.negative,
        (ExprKind::Ident(x), ExprKind::Ident(y)) => x == y,
        _ => false,
    }
}

// ---------------------------------------------------------------------------------------------
// Planning

struct Planner<'a> {
    a: &'a Analysis,
    templates: &'a HashMap<FuncId, Rc<Template>>,
    plan: HashMap<NodeId, Rewrite>,
    /// Enclosing classes and functions.
    class: Vec<ClassId>,
    func: Vec<FuncId>,
    /// Local names per function (with their enclosing functions').
    locals: HashMap<FuncId, HashSet<String>>,
    /// Member names visible in each class (its hierarchy's).
    members: HashMap<ClassId, HashSet<String>>,
    /// Direct subclasses.
    children: HashMap<ClassId, Vec<ClassId>>,
    /// The expression being visited is a condition (its truth value only is used).
    in_cond: bool,
    /// Strict mode: static types must not change.
    strict: bool,
    /// Inside a `global` initialiser (strict mode types globals before functions' results:
    /// a call is `any` there, its inlined body would not be).
    in_global: bool,
    /// Calls that are expression statements (their value unused).
    statement_calls: HashSet<NodeId>,
}

impl<'a> Planner<'a> {
    fn new(a: &'a Analysis, templates: &'a HashMap<FuncId, Rc<Template>>) -> Self {
        let mut locals: HashMap<FuncId, HashSet<String>> = HashMap::new();
        for v in &a.vars {
            locals.entry(v.func).or_default().insert(v.name.clone());
        }
        let mut children: HashMap<ClassId, Vec<ClassId>> = HashMap::new();
        for (i, c) in a.classes.iter().enumerate() {
            if let Some(p) = c.parent {
                children.entry(p).or_default().push(i);
            }
        }
        let mut members = HashMap::new();
        for i in 0..a.classes.len() {
            let mut names = HashSet::new();
            let mut k = Some(i);
            while let Some(ci) = k {
                let c = &a.classes[ci];
                names.extend(c.fields.iter().map(|f| f.name.clone()));
                names.extend(c.static_fields.iter().map(|f| f.name.clone()));
                names.extend(c.methods.iter().map(|m| m.name.clone()));
                names.extend(c.static_methods.iter().map(|m| m.name.clone()));
                k = c.parent;
            }
            members.insert(i, names);
        }
        Planner {
            a,
            templates,
            plan: HashMap::new(),
            class: Vec::new(),
            func: vec![0],
            locals,
            members,
            children,
            in_cond: false,
            strict: false,
            in_global: false,
            statement_calls: HashSet::new(),
        }
    }

    fn ty(&self, e: &Expr) -> Option<&Type> {
        self.a.types.get(&NodeId::of(e))
    }

    /// The class `e` is statically an instance of (possibly null).
    fn instance_class(&self, e: &Expr) -> Option<ClassId> {
        match self.ty(e)? {
            Type::Instance(c) => Some(*c),
            Type::Union(ts) => {
                let mut c = None;
                for t in ts {
                    match t {
                        Type::Instance(k) if c.is_none() => c = Some(*k),
                        Type::Null => {}
                        _ => return None,
                    }
                }
                c
            }
            _ => None,
        }
    }

    fn numeric(&self, e: &Expr) -> bool {
        matches!(self.ty(e), Some(Type::Int | Type::Real))
    }

    /// Instances of `c` are always true: the hierarchy declares an instance field, and no
    /// built-in class is extended.
    fn always_true(&self, c: ClassId) -> bool {
        let mut fields = 0;
        let mut k = Some(c);
        while let Some(ci) = k {
            let cl = &self.a.classes[ci];
            if cl.builtin_parent.is_some() || cl.enum_info.is_some() {
                return false;
            }
            fields += cl.fields.len();
            k = cl.parent;
        }
        fields > 0
    }

    fn descendants_define(&self, c: ClassId, name: &str) -> bool {
        let mut stack = self.children.get(&c).cloned().unwrap_or_default();
        while let Some(k) = stack.pop() {
            let cl = &self.a.classes[k];
            if cl.methods.iter().any(|m| m.name == name) || cl.fields.iter().any(|f| f.name == name)
            {
                return true;
            }
            stack.extend(self.children.get(&k).cloned().unwrap_or_default());
        }
        false
    }

    /// The method `o.name(args)` calls when `o` is an instance of `c`.
    fn resolve_method(&self, c: ClassId, name: &str, argc: usize) -> Option<FuncId> {
        if self.descendants_define(c, name) {
            return None;
        }
        let mut k = Some(c);
        while let Some(ci) = k {
            let cl = &self.a.classes[ci];
            if cl.fields.iter().any(|f| f.name == name) {
                return None;
            }
            let ms: Vec<_> = cl.methods.iter().filter(|m| m.name == name).collect();
            if !ms.is_empty() {
                return match ms.as_slice() {
                    [m] if m.min == argc && m.max == argc => Some(m.func),
                    _ => None,
                };
            }
            k = cl.parent;
        }
        None
    }

    /// Names visible at the current point that could capture a free name of a body.
    fn captures(&self, t: &Template) -> bool {
        let mut f = self.func.last().copied();
        while let Some(fid) = f {
            if let Some(ls) = self.locals.get(&fid)
                && t.free.iter().any(|n| ls.contains(n))
            {
                return true;
            }
            f = self.a.funcs[fid].parent;
        }
        if let Some(c) = self.class.last()
            && let Some(ms) = self.members.get(c)
            && t.free.iter().any(|n| ms.contains(n))
        {
            return true;
        }
        false
    }

    fn plan_call(&mut self, e: &Expr) {
        let ExprKind::Call { callee, args } = &e.kind else {
            return;
        };
        let (fid, instance) = match &callee.kind {
            ExprKind::Ident(_) => match self.a.bindings.get(&NodeId::of(&**callee)) {
                Some(Binding::Function(f)) => (*f, false),
                _ => return,
            },
            ExprKind::Member {
                object,
                name,
                optional: false,
            } => {
                if let ExprKind::Ident(_) = &object.kind
                    && let Some(Binding::Class(c)) = self.a.bindings.get(&NodeId::of(&**object))
                {
                    let cl = &self.a.classes[*c];
                    let ms: Vec<_> = cl
                        .static_methods
                        .iter()
                        .filter(|m| m.name == name.name)
                        .collect();
                    match ms.as_slice() {
                        [m] if m.min == args.len() && m.max == args.len() => (m.func, false),
                        _ => return,
                    }
                } else {
                    let receiver_ok = match &object.kind {
                        ExprKind::This => true,
                        ExprKind::Ident(_) => matches!(
                            self.a.bindings.get(&NodeId::of(&**object)),
                            Some(Binding::Local(_) | Binding::Global(_))
                        ),
                        _ => false,
                    };
                    if !receiver_ok {
                        return;
                    }
                    let Some(c) = self.instance_class(object) else {
                        return;
                    };
                    match self.resolve_method(c, &name.name, args.len()) {
                        Some(f) => (f, true),
                        None => return,
                    }
                }
            }
            _ => return,
        };
        let Some(t) = self.templates.get(&fid) else {
            return;
        };
        if t.params.len() != args.len() || (instance && t.owner.is_none()) {
            return;
        }
        if t.non_public && self.class.last().copied() != t.owner {
            return;
        }
        if t.statement && (self.strict || !self.statement_calls.contains(&NodeId::of(e))) {
            return;
        }
        if self.strict && (self.in_global || self.ty(e) != Some(&t.body_type)) {
            return;
        }
        if self.captures(t) {
            return;
        }
        // Arguments: exact types for typed parameters; complex ones pure, once, in order.
        let mut last = None;
        for (i, arg) in args.iter().enumerate() {
            if let Some(pt) = &t.param_types[i]
                && self.ty(arg) != Some(pt)
            {
                return;
            }
            // A statement body may store a parameter into a typed field or container: the
            // conversion depends on the value's static type, `any` for an untyped parameter.
            if t.statement && t.param_types[i].is_none() && self.ty(arg) != Some(&Type::Any) {
                return;
            }
            if !simple(arg) {
                let n = t.uses.iter().filter(|&&u| u == i).count();
                if !pure(arg) || n > 1 {
                    return;
                }
                if n == 1 {
                    let at = t.uses.iter().position(|&u| u == i);
                    if at < last {
                        return;
                    }
                    last = at;
                }
            }
        }
        self.plan
            .insert(NodeId::of(e), Rewrite::Inline(t.clone(), instance));
    }

    fn plan_binary(&mut self, e: &Expr) {
        let ExprKind::Binary {
            op, left, right, ..
        } = &e.kind
        else {
            return;
        };
        use BinaryOp::*;
        match op {
            Ne | StrictNe if self.in_cond && !self.strict => {
                let (x, keep_left) = match (&left.kind, &right.kind) {
                    (_, ExprKind::Null) => (left, true),
                    (ExprKind::Null, _) => (right, false),
                    _ => return,
                };
                if let Some(c) = self.instance_class(x)
                    && self.always_true(c)
                {
                    self.plan.insert(NodeId::of(e), Rewrite::Operand(keep_left));
                }
            }
            Assign => {
                let ExprKind::Binary {
                    op: inner,
                    left: l2,
                    right: y,
                    ..
                } = &right.kind
                else {
                    return;
                };
                let compound = match inner {
                    Add => AddAssign,
                    Sub => SubAssign,
                    Mul => MulAssign,
                    Div => DivAssign,
                    IntDiv => IntDivAssign,
                    Mod => ModAssign,
                    BitAnd => BitAndAssign,
                    BitOr => BitOrAssign,
                    BitXor => BitXorAssign,
                    Shl => ShlAssign,
                    Shr => ShrAssign,
                    UShr => UShrAssign,
                    _ => return,
                };
                let target_ok = match &left.kind {
                    ExprKind::Ident(_) => true,
                    ExprKind::Member {
                        object,
                        optional: false,
                        ..
                    } => simple(object),
                    ExprKind::Index {
                        target,
                        index,
                        optional: false,
                    } => simple(target) && simple(index),
                    _ => false,
                };
                // Numbers of one type: no conversion differs between the two forms.
                if target_ok
                    && same_place(left, l2)
                    && pure(y)
                    && self.numeric(l2)
                    && self.ty(l2) == self.ty(right)
                    && self.ty(left) == self.ty(l2)
                {
                    self.plan.insert(NodeId::of(e), Rewrite::Compound(compound));
                }
            }
            Mul | MulAssign
                if matches!(self.ty(left), Some(Type::Int))
                    && matches!(self.ty(right), Some(Type::Int)) =>
            {
                if let Some(k) = power_of_two(right) {
                    self.plan.insert(NodeId::of(e), Rewrite::Shift(k, false));
                } else if *op == Mul
                    && let Some(k) = power_of_two(left)
                {
                    self.plan.insert(NodeId::of(e), Rewrite::Shift(k, true));
                }
            }
            Div => {
                if self.numeric(left)
                    && let Some(f) = inverse_power_of_two(right)
                {
                    self.plan.insert(NodeId::of(e), Rewrite::MulBy(f));
                }
            }
            _ => {}
        }
    }
}

/// `k` when `e` is the integer literal `2ᵏ` (1 ≤ k ≤ 62).
fn power_of_two(e: &Expr) -> Option<u32> {
    match &e.kind {
        ExprKind::Number(NumberLit {
            value: NumberValue::Integer(i),
            negative: false,
            ..
        }) if *i > 1 && (i & (i - 1)) == 0 => Some(i.trailing_zeros()),
        _ => None,
    }
}

/// `2⁻ᵏ` when `e` is the literal `2ᵏ` (k ≥ 1).
fn inverse_power_of_two(e: &Expr) -> Option<f64> {
    let ExprKind::Number(n) = &e.kind else {
        return None;
    };
    if n.negative {
        return None;
    }
    let v = match n.value {
        NumberValue::Integer(i) if i > 1 && (i & (i - 1)) == 0 => i as f64,
        NumberValue::Real(r) if r > 1.0 && r.is_finite() => {
            let (m, _) = frexp(r);
            if m != 0.5 {
                return None;
            }
            r
        }
        _ => return None,
    };
    let inv = 1.0 / v;
    (inv * v == 1.0 && inv.is_normal()).then_some(inv)
}

fn frexp(x: f64) -> (f64, i32) {
    let bits = x.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32;
    let mant = f64::from_bits((bits & !(0x7ff << 52)) | (1022 << 52));
    (mant, exp - 1022)
}

impl VisitMut for Planner<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Expr(e) = &s.kind {
            self.statement_calls.insert(NodeId::of(e));
        }
        match &s.kind {
            StmtKind::Function(f) => {
                let fid = self.a.func_nodes.get(&NodeId::of(&**f)).copied();
                if let Some(fid) = fid {
                    self.func.push(fid);
                }
                walk_stmt(self, s);
                if fid.is_some() {
                    self.func.pop();
                }
            }
            StmtKind::Class(c) => {
                let cid = self.a.class_names.get(&c.name.name).copied();
                if let Some(cid) = cid {
                    self.class.push(cid);
                }
                walk_stmt(self, s);
                if cid.is_some() {
                    self.class.pop();
                }
            }
            StmtKind::If(_) | StmtKind::While(_) | StmtKind::DoWhile(_) | StmtKind::For(_) => {
                self.cond_stmt(s)
            }
            StmtKind::Global(_) => {
                self.in_global = true;
                walk_stmt(self, s);
                self.in_global = false;
            }
            _ => walk_stmt(self, s),
        }
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        let fid = self.a.func_nodes.get(&NodeId::of(&*m)).copied();
        if let Some(fid) = fid {
            self.func.push(fid);
        }
        walk_member(self, m);
        if fid.is_some() {
            self.func.pop();
        }
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        let in_cond = self.in_cond;
        let fid = match &e.kind {
            ExprKind::Lambda(l) => self.a.func_nodes.get(&NodeId::of(&**l)).copied(),
            ExprKind::Function(f) => self.a.func_nodes.get(&NodeId::of(&**f)).copied(),
            _ => None,
        };
        if let Some(f) = fid {
            self.func.push(f);
        }
        self.plan_call(e);
        self.plan_binary(e);
        // Which children are conditions.
        match &mut e.kind {
            ExprKind::Binary {
                op: BinaryOp::And | BinaryOp::Or,
                left,
                right,
                ..
            } => {
                self.in_cond = true;
                self.visit_expr(left);
                self.visit_expr(right);
            }
            ExprKind::Unary {
                op: UnaryOp::Not | UnaryOp::NotKeyword,
                operand,
                ..
            } => {
                self.in_cond = true;
                self.visit_expr(operand);
            }
            ExprKind::Ternary {
                cond,
                then,
                otherwise,
            } => {
                self.in_cond = true;
                self.visit_expr(cond);
                self.in_cond = false;
                self.visit_expr(then);
                self.visit_expr(otherwise);
            }
            ExprKind::Paren(x) => self.visit_expr(x),
            _ => {
                self.in_cond = false;
                walk_expr(self, e);
            }
        }
        self.in_cond = in_cond;
        if fid.is_some() {
            self.func.pop();
        }
    }
}

impl Planner<'_> {
    /// Statements with a condition: the condition is visited as one.
    fn cond_stmt(&mut self, s: &mut Stmt) {
        match &mut s.kind {
            StmtKind::If(i) => self.if_stmt(i),
            StmtKind::While(w) => {
                self.cond(&mut w.cond);
                self.visit_body(&mut w.body);
            }
            StmtKind::DoWhile(d) => {
                self.visit_body(&mut d.body);
                self.cond(&mut d.cond);
            }
            StmtKind::For(f) => {
                self.visit_expr(&mut f.init);
                self.cond(&mut f.cond);
                self.visit_expr(&mut f.incr);
                self.visit_body(&mut f.body);
            }
            _ => walk_stmt(self, s),
        }
    }

    fn if_stmt(&mut self, i: &mut IfStmt) {
        self.cond(&mut i.cond);
        self.visit_body(&mut i.then_body);
        if let Some(e) = &mut i.else_branch {
            match &mut e.kind {
                ElseKind::If(i2) => self.if_stmt(i2),
                ElseKind::Else(b) => self.visit_body(b),
            }
        }
    }

    fn cond(&mut self, e: &mut Expr) {
        let saved = self.in_cond;
        self.in_cond = true;
        self.visit_expr(e);
        self.in_cond = saved;
    }
}

// ---------------------------------------------------------------------------------------------
// Applying

struct Apply {
    plan: HashMap<NodeId, Rewrite>,
}

impl VisitMut for Apply {
    fn visit_expr(&mut self, e: &mut Expr) {
        let id = NodeId::of(&*e);
        walk_expr(self, e);
        let Some(r) = self.plan.remove(&id) else {
            return;
        };
        match r {
            Rewrite::Inline(t, instance) => {
                let ExprKind::Call { callee, args } = &e.kind else {
                    return;
                };
                let receiver = match (&callee.kind, instance) {
                    (ExprKind::Member { object, .. }, true) => Some((**object).clone()),
                    _ => None,
                };
                let mut body = t.body.clone();
                let mut sub = Subst {
                    params: &t.params,
                    args,
                    receiver: receiver.as_ref(),
                };
                sub.visit_expr(&mut body);
                body.span = e.span;
                *e = body;
            }
            Rewrite::Operand(left) => {
                let ExprKind::Binary {
                    left: l, right: r, ..
                } = &mut e.kind
                else {
                    return;
                };
                let keep = if left { &mut **l } else { &mut **r };
                *e = std::mem::replace(
                    keep,
                    Expr {
                        kind: ExprKind::Null,
                        span: e.span,
                    },
                );
            }
            Rewrite::Compound(op) => {
                let ExprKind::Binary { op: o, right, .. } = &mut e.kind else {
                    return;
                };
                let ExprKind::Binary { right: y, .. } = &mut right.kind else {
                    return;
                };
                let y = std::mem::replace(
                    &mut **y,
                    Expr {
                        kind: ExprKind::Null,
                        span: Span::default(),
                    },
                );
                *o = op;
                **right = y;
            }
            Rewrite::Shift(k, power_left) => {
                let ExprKind::Binary {
                    op, left, right, ..
                } = &mut e.kind
                else {
                    return;
                };
                if power_left {
                    std::mem::swap(left, right);
                }
                *op = if *op == BinaryOp::MulAssign {
                    BinaryOp::ShlAssign
                } else {
                    BinaryOp::Shl
                };
                **right = crate::comptime::number(
                    k.to_string(),
                    false,
                    NumberValue::Integer(i64::from(k)),
                    right.span,
                );
            }
            Rewrite::MulBy(f) => {
                let ExprKind::Binary { op, right, .. } = &mut e.kind else {
                    return;
                };
                *op = BinaryOp::Mul;
                let raw = format!("{f:?}");
                **right = Expr {
                    kind: ExprKind::Number(NumberLit {
                        raw,
                        negative: false,
                        value: NumberValue::Real(f),
                    }),
                    span: right.span,
                };
            }
        }
    }
}

struct Subst<'a> {
    params: &'a [String],
    args: &'a [Expr],
    receiver: Option<&'a Expr>,
}

impl VisitMut for Subst<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        match &e.kind {
            ExprKind::Ident(n) => {
                if let Some(i) = self.params.iter().position(|p| p == n) {
                    *e = self.args[i].clone();
                }
            }
            ExprKind::This => {
                if let Some(r) = self.receiver {
                    *e = r.clone();
                }
            }
            _ => walk_expr(self, e),
        }
    }
}
