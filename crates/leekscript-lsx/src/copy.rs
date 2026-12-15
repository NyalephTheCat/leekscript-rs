//! `clone(instance)` through the class's own field initialisers.
//!
//! `clone(u)` costs 1 + the number of fields (operations spec §3.3). Field initialisers are
//! evaluated without static charges (§2.4), so an instance built by `new` whose initialisers
//! read the source's fields copies them for free. Each instance field `f = D` of an eligible
//! class `U` becomes
//!
//! ```text
//! f = U.__lsxC ? U.__lsxS.f : D
//! ```
//!
//! and `U` gets `static __lsxS`, `static __lsxC` and
//!
//! ```text
//! static __lsxCopy(s) { U.__lsxS = s; U.__lsxC = true; var r = new U(); U.__lsxC = false;
//!                       r.g = s.g; … return r }
//! ```
//!
//! (`r.g = s.g` for the fields declared without initialiser, whose defaults depend on type and
//! version). A ternary charges its branches only when their static costs differ (§2.2): the
//! cheaper branch is padded with `?? null` (an identity, 1 each) to the other's cost, so neither
//! a normal construction nor a copy pays anything for it, and the default `D` is not evaluated
//! during a copy. Before the statics are initialised `__lsxC` is null (false): constructions
//! during class initialisation take the normal branch.
//!
//! A copy then costs 5 + 3 per field without initialiser (+1 for the call from outside the
//! class, +2 for the null test when the source may be null) instead of 1 + fields; classes are
//! rewritten only where that saves at least [`MIN_SAVING`]. Eligible: no parent, no subclass,
//! no built-in parent, no field without initialiser that is `final`, every initialiser's static
//! cost known, no constructor callable without arguments other than an empty one (an empty
//! `constructor() {}` is added when other constructors exist). Verified on the Java generator
//! (leekwars-bloom `docs/bench.md`, Q7).

use std::collections::{HashMap, HashSet};

use leekscript_analysis::{Analysis, Binding, ClassId, NodeId, Type};
use leekscript_syntax::Program;
use leekscript_syntax::Span;
use leekscript_syntax::ast::*;

use crate::visit::{VisitMut, walk_expr, walk_program, walk_stmt};

/// Least saving per copy for a class to be rewritten.
pub const MIN_SAVING: i64 = 2;

const SRC: &str = "__lsxS";
const FLAG: &str = "__lsxC";
const COPY: &str = "__lsxCopy";
const COPY_N: &str = "__lsxCopyN";
/// Names this pass adds (a class already having one was rewritten).
const OWN: &[&str] = &[SRC, FLAG, COPY, COPY_N];

/// Rewrites the eligible classes and their `clone` calls; the number of calls rewritten.
pub fn run(program: &mut Program, a: &Analysis) -> usize {
    // Clone sites by class, and whether some may receive null.
    let mut sites = Sites {
        a,
        found: HashMap::new(),
        class: Vec::new(),
    };
    walk_program(&mut sites, program);
    if sites.found.is_empty() {
        return 0;
    }
    let mut children: HashSet<ClassId> = HashSet::new();
    for c in &a.classes {
        if let Some(p) = c.parent {
            children.insert(p);
        }
    }
    let mut plans: HashMap<ClassId, Plan> = HashMap::new();
    for s in &program.statements {
        let StmtKind::Class(c) = &s.kind else {
            continue;
        };
        let Some(&cid) = a.class_names.get(&c.name.name) else {
            continue;
        };
        let Some(uses) = sites.found.get(&cid) else {
            continue;
        };
        let info = &a.classes[cid];
        if info.parent.is_some()
            || info.builtin_parent.is_some()
            || info.enum_info.is_some()
            || children.contains(&cid)
        {
            continue;
        }
        if let Some(p) = plan(a, c, uses) {
            plans.insert(cid, p);
        }
    }
    if plans.is_empty() {
        return 0;
    }
    // Rewrite the calls, then the classes.
    let mut rw = Rewrite {
        a,
        plans: &plans,
        class: Vec::new(),
        done: 0,
        ids: sites
            .found
            .iter()
            .flat_map(|(c, v)| v.iter().map(move |(id, _)| (*id, *c)))
            .collect(),
    };
    walk_program(&mut rw, program);
    let done = rw.done;
    for s in &mut program.statements {
        if let StmtKind::Class(c) = &mut s.kind
            && let Some(&cid) = a.class_names.get(&c.name.name)
            && let Some(p) = plans.get(&cid)
        {
            rewrite_class(c, p);
        }
    }
    done
}

struct Plan {
    /// Field name → padding of (copy branch, default) to equal costs; `None`: copied in the
    /// method (no initialiser).
    fields: Vec<(String, Option<(usize, usize)>)>,
    add_constructor: bool,
    needs_null_test: bool,
}

fn plan(a: &Analysis, c: &ClassDecl, uses: &[(NodeId, bool)]) -> Option<Plan> {
    let mut fields = Vec::new();
    let mut n = 0i64;
    let mut explicit = 0i64;
    let mut ctors = 0;
    for m in &c.members {
        match &m.kind {
            MemberKind::Field { name, init, .. } if m.static_span.is_none() => {
                if OWN.contains(&name.name.as_str()) {
                    return None;
                }
                n += 1;
                match init {
                    Some(e) => {
                        let d = static_cost(a, e)?;
                        // The copy branch `U.__lsxS.f` costs 1.
                        let pad = if d >= 1 { (d as usize - 1, 0) } else { (0, 1) };
                        fields.push((name.name.clone(), Some(pad)));
                    }
                    None => {
                        if m.final_span.is_some() {
                            return None;
                        }
                        explicit += 1;
                        fields.push((name.name.clone(), None));
                    }
                }
            }
            MemberKind::Field { name, .. } | MemberKind::Method { name, .. } => {
                if OWN.contains(&name.name.as_str()) {
                    return None;
                }
            }
            MemberKind::Constructor { params, body } => {
                ctors += 1;
                let min = params.iter().filter(|p| p.default.is_none()).count();
                if min == 0 && (!body.statements.is_empty() || !params.is_empty()) {
                    return None;
                }
            }
        }
    }
    let has_empty = c.members.iter().any(|m| {
        matches!(&m.kind, MemberKind::Constructor { params, body }
            if params.is_empty() && body.statements.is_empty())
    });
    let needs_null_test = uses.iter().any(|&(_, maybe_null)| maybe_null);
    let copy_cost = 5 + 3 * explicit + 1 + if needs_null_test { 2 } else { 0 };
    if 1 + n - copy_cost < MIN_SAVING {
        return None;
    }
    Some(Plan {
        fields,
        add_constructor: ctors > 0 && !has_empty,
        needs_null_test,
    })
}

/// Static cost of an expression (operations spec §2.2, §2.4), when known.
pub fn static_cost(a: &Analysis, e: &Expr) -> Option<i64> {
    use BinaryOp::*;
    let c = |x: &Expr| static_cost(a, x);
    Some(match &e.kind {
        ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::Null
        | ExprKind::This
        | ExprKind::Lambda(_)
        | ExprKind::Function(_) => 0,
        ExprKind::Ident(_) => match a.bindings.get(&NodeId::of(e)) {
            Some(Binding::Field(..)) => 1,
            Some(_) => 0,
            None => return None,
        },
        ExprKind::Paren(x) => c(x)?,
        ExprKind::Member { object, .. } => {
            let on_class = matches!(
                a.bindings.get(&NodeId::of(&**object)),
                Some(Binding::Class(_))
            );
            c(object)? + if on_class { 0 } else { 1 }
        }
        ExprKind::Index { target, index, .. } => c(target)? + c(index)?,
        ExprKind::Unary { op, operand, .. } => {
            // `@x` and the `new` node cost nothing (§2.2).
            c(operand)?
                + if matches!(op, UnaryOp::Ref | UnaryOp::New) {
                    0
                } else {
                    1
                }
        }
        ExprKind::Postfix { operand, .. } => c(operand)? + 1,
        ExprKind::Cast { expr, .. } => c(expr)? + 1,
        ExprKind::Binary {
            op, left, right, ..
        } => {
            let (l, r) = (c(left)?, c(right)?);
            match op {
                And | Or => 0,
                Elvis => l + 1,
                Mul | MulAssign => l + r + 2,
                Div | DivAssign | IntDiv | IntDivAssign | Mod | ModAssign => l + r + 5,
                Pow | PowAssign => l + r + 7,
                _ => l + r + 1,
            }
        }
        ExprKind::Ternary {
            cond,
            then,
            otherwise,
        } => {
            let (x, y) = (c(then)?, c(otherwise)?);
            1 + c(cond)? + if x == y { x } else { 0 }
        }
        ExprKind::Array(xs) => xs.iter().map(|x| Some(2 + c(x)?)).sum::<Option<i64>>()?,
        ExprKind::Map(es) => es
            .iter()
            .map(|m| Some(2 + c(&m.key)? + c(&m.value)?))
            .sum::<Option<i64>>()?,
        ExprKind::Object(fs) => fs.iter().map(|f| c(&f.value)).sum::<Option<i64>>()?,
        ExprKind::Call { callee, args } => {
            let args: i64 = args.iter().map(c).sum::<Option<i64>>()?;
            let extra = match &callee.kind {
                ExprKind::Ident(name) => match a.bindings.get(&NodeId::of(&**callee)) {
                    Some(Binding::Function(_) | Binding::Class(_) | Binding::Local(_)) => 0,
                    Some(Binding::System(_)) => leekscript_runtime::stdlib::FUNCTIONS
                        .iter()
                        .find(|f| f.name == name.as_str())
                        .map(|f| f.cost)?,
                    _ => return None,
                },
                ExprKind::Member { object, .. } => c(object)? + 1,
                _ => return None,
            };
            args + extra
        }
        _ => return None,
    })
}

struct Sites<'a> {
    a: &'a Analysis,
    /// Class → (call node, the source may be null).
    found: HashMap<ClassId, Vec<(NodeId, bool)>>,
    class: Vec<ClassId>,
}

impl VisitMut for Sites<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Class(c) = &s.kind
            && let Some(&cid) = self.a.class_names.get(&c.name.name)
        {
            self.class.push(cid);
            walk_stmt(self, s);
            self.class.pop();
            return;
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Call { callee, args } = &e.kind
            && let [arg] = args.as_slice()
            && let ExprKind::Ident(name) = &callee.kind
            && name == "clone"
            && matches!(
                self.a.bindings.get(&NodeId::of(&**callee)),
                Some(Binding::System(_))
            )
        {
            let ty = self.a.types.get(&NodeId::of(arg));
            let class = match ty {
                Some(Type::Instance(c)) => Some(*c),
                _ => None,
            };
            if let Some(c) = class {
                let maybe_null = !matches!(arg.kind, ExprKind::This);
                self.found
                    .entry(c)
                    .or_default()
                    .push((NodeId::of(&*e), maybe_null));
            }
        }
        walk_expr(self, e);
    }
}

struct Rewrite<'a> {
    a: &'a Analysis,
    plans: &'a HashMap<ClassId, Plan>,
    class: Vec<ClassId>,
    /// Clone calls → the class copied.
    ids: HashMap<NodeId, ClassId>,
    done: usize,
}

impl VisitMut for Rewrite<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Class(c) = &s.kind
            && let Some(&cid) = self.a.class_names.get(&c.name.name)
        {
            self.class.push(cid);
            walk_stmt(self, s);
            self.class.pop();
            return;
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        let site = self.ids.get(&NodeId::of(&*e)).copied();
        walk_expr(self, e);
        let Some(cid) = site else {
            return;
        };
        let Some(p) = self.plans.get(&cid) else {
            return;
        };
        let ExprKind::Call { callee, args } = &mut e.kind else {
            return;
        };
        let inside = self.class.last() == Some(&cid);
        let is_this = matches!(args[0].kind, ExprKind::This);
        let method = if p.needs_null_test && !is_this {
            COPY_N
        } else {
            COPY
        };
        let span = callee.span;
        // Inside the class the implicit call costs nothing (operations spec §2.4).
        callee.kind = if inside {
            ExprKind::Ident(method.into())
        } else {
            ExprKind::Member {
                object: Box::new(Expr {
                    kind: ExprKind::Ident(self.a.classes[cid].name.clone()),
                    span,
                }),
                name: Ident {
                    name: method.into(),
                    span,
                },
                optional: false,
            }
        };
        self.done += 1;
    }
}

fn ident(name: &str) -> Ident {
    Ident {
        name: name.into(),
        span: Span::default(),
    }
}

fn expr(kind: ExprKind) -> Expr {
    Expr {
        kind,
        span: Span::default(),
    }
}

fn id(name: &str) -> Expr {
    expr(ExprKind::Ident(name.into()))
}

fn member(object: Expr, name: &str) -> Expr {
    expr(ExprKind::Member {
        object: Box::new(object),
        name: ident(name),
        optional: false,
    })
}

fn bin(op: BinaryOp, left: Expr, right: Expr) -> Expr {
    expr(ExprKind::Binary {
        op,
        op_span: Span::default(),
        left: Box::new(left),
        right: Box::new(right),
    })
}

fn pad(mut e: Expr, n: usize) -> Expr {
    for _ in 0..n {
        e = bin(BinaryOp::Coalesce, e, expr(ExprKind::Null));
    }
    e
}

fn stmt(kind: StmtKind) -> Stmt {
    Stmt {
        kind,
        span: Span::default(),
    }
}

fn rewrite_class(c: &mut ClassDecl, p: &Plan) {
    let class = c.name.name.clone();
    let k = || id(&class);
    for m in &mut c.members {
        if m.static_span.is_some() {
            continue;
        }
        if let MemberKind::Field { name, init, .. } = &mut m.kind
            && let Some((_, Some((pc, pd)))) = p.fields.iter().find(|(f, _)| *f == name.name)
            && let Some(d) = init.take()
        {
            let copy = pad(member(member(k(), SRC), &name.name), *pc);
            *init = Some(expr(ExprKind::Ternary {
                cond: Box::new(member(k(), FLAG)),
                then: Box::new(copy),
                otherwise: Box::new(pad(d, *pd)),
            }));
        }
    }
    let class_type = || TypeExpr {
        kind: TypeKind::Named(class.clone()),
        span: Span::default(),
    };
    let static_field = |name: &str, ty: Option<TypeExpr>, value: Option<Expr>| ClassMember {
        annotations: Vec::new(),
        access: None,
        static_span: Some(Span::default()),
        final_span: None,
        kind: MemberKind::Field {
            ty,
            name: ident(name),
            init: value,
        },
        span: Span::default(),
    };
    // The copy's body.
    let assign = |l: Expr, r: Expr| stmt(StmtKind::Expr(bin(BinaryOp::Assign, l, r)));
    let mut body = vec![
        assign(member(k(), SRC), id("s")),
        assign(member(k(), FLAG), expr(ExprKind::Bool(true))),
        stmt(StmtKind::Var(VarDecl {
            annotations: Vec::new(),
            kind: DeclKind::Var(Span::default()),
            items: vec![VarItem {
                name: ident("r"),
                // `U()` is `new U()` (same cost).
                init: Some(expr(ExprKind::Call {
                    callee: Box::new(k()),
                    args: Vec::new(),
                })),
                span: Span::default(),
            }],
        })),
        assign(member(k(), FLAG), expr(ExprKind::Bool(false))),
    ];
    for (f, how) in &p.fields {
        if how.is_none() {
            body.push(assign(member(id("r"), f), member(id("s"), f)));
        }
    }
    let ret = |e: Expr| {
        stmt(StmtKind::Return(ReturnStmt {
            optional: false,
            value: Some(e),
        }))
    };
    body.push(ret(id("r")));
    let method = |name: &str, statements: Vec<Stmt>| ClassMember {
        annotations: Vec::new(),
        access: None,
        static_span: Some(Span::default()),
        final_span: None,
        kind: MemberKind::Method {
            ret: None,
            name: ident(name),
            params: vec![Param {
                ty: Some(class_type()),
                reference: None,
                name: ident("s"),
                default: None,
                span: Span::default(),
            }],
            guard: None,
            body: Block {
                statements,
                span: Span::default(),
            },
        },
        span: Span::default(),
    };
    let mut added = vec![
        // Typed: the copies read typed fields (no conversion warnings, direct accesses); a
        // typed static without initialiser starts null.
        static_field(SRC, Some(class_type()), None),
        static_field(FLAG, None, Some(expr(ExprKind::Bool(false)))),
    ];
    if p.needs_null_test {
        let mut guarded = vec![stmt(StmtKind::If(IfStmt {
            cond: expr(ExprKind::Unary {
                op: UnaryOp::Not,
                op_span: Span::default(),
                operand: Box::new(id("s")),
            }),
            then_body: Body::Single(Box::new(ret(expr(ExprKind::Null)))),
            else_branch: None,
        }))];
        guarded.extend(body.iter().cloned());
        added.push(method(COPY_N, guarded));
    }
    added.push(method(COPY, body));
    if p.add_constructor {
        added.push(ClassMember {
            annotations: Vec::new(),
            access: None,
            static_span: None,
            final_span: None,
            kind: MemberKind::Constructor {
                params: Vec::new(),
                body: Block {
                    statements: Vec::new(),
                    span: Span::default(),
                },
            },
            span: Span::default(),
        });
    }
    // Statics first: they exist before anything of the class runs.
    added.append(&mut c.members);
    c.members = added;
}
