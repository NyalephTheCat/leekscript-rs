//! Constructor field assignments moved into the field initialisers.
//!
//! A field assignment in a constructor costs 2; a field initialiser has no static charge
//! (operations spec §2.4; measured on the Java generator 2026-12-15: a constructor setting 10
//! fields costs 21, the same object built through initialisers 1, plus 1 per argument passed).
//! In an eligible class `E`, the constructor's leading assignments `f = R` (`this.f = R`), with
//! `R` pure over the parameters, become initialisers reading the arguments from statics:
//!
//! ```text
//! f = R[p → E.__lsxPi]
//! static __lsxMake(p…) { E.__lsxP0 = p0; …; return E() }
//! ```
//!
//! and every `new E(args)` / `E(args)` becomes `E.__lsxMake(args)` (implicit inside `E`). The
//! constructor keeps its other statements and its parameters (it is removed when none remain).
//!
//! Every construction must go through `__lsxMake`: classes used as a value (reflection,
//! `class`) are left alone, since a construction the rewrite cannot see would skip the moved
//! assignments. Eligible: no parent, subclass, built-in parent or enum; one constructor, without default or
//! reference parameters; the moved fields' defaults `D` free of effects (they are no longer
//! evaluated) and every other initialiser unable to run user code (it would run while the
//! statics are set). `R` reads parameters, literals, statics and globals only (no field, no
//! call), so evaluating it in field order instead of statement order changes nothing. Applied
//! when it saves at least [`crate::copy::MIN_SAVING`] per construction.

use std::collections::{HashMap, HashSet};

use leekscript_analysis::{Analysis, Binding, ClassId, NodeId};
use leekscript_syntax::Program;
use leekscript_syntax::Span;
use leekscript_syntax::ast::*;

use crate::copy::MIN_SAVING;
use crate::visit::{VisitMut, walk_expr, walk_program, walk_stmt};

const MAKE: &str = "__lsxMake";

fn arg_static(i: usize) -> String {
    format!("__lsxP{i}")
}

/// Rewrites the eligible classes and their constructions; the number of classes rewritten.
pub fn run(program: &mut Program, a: &Analysis) -> usize {
    let mut sites = Sites {
        a,
        ok: HashSet::new(),
        uses: HashMap::new(),
    };
    walk_program(&mut sites, program);
    let mut children: HashSet<ClassId> = HashSet::new();
    for c in &a.classes {
        if let Some(p) = c.parent {
            children.insert(p);
        }
    }
    let trivial = trivial_classes(program, a);
    let mut plans: HashMap<ClassId, Plan> = HashMap::new();
    for s in &program.statements {
        let StmtKind::Class(c) = &s.kind else {
            continue;
        };
        let Some(&cid) = a.class_names.get(&c.name.name) else {
            continue;
        };
        let Some(u) = sites.uses.get(&cid) else {
            continue;
        };
        let info = &a.classes[cid];
        if u.constructions == 0
            || u.escapes
            || info.parent.is_some()
            || info.builtin_parent.is_some()
            || info.enum_info.is_some()
            || children.contains(&cid)
        {
            continue;
        }
        if let Some(p) = plan(a, c, cid, u, &trivial) {
            plans.insert(cid, p);
        }
    }
    if plans.is_empty() {
        return 0;
    }
    let mut rw = Rewrite {
        a,
        plans: &plans,
        class: Vec::new(),
    };
    walk_program(&mut rw, program);
    for s in &mut program.statements {
        if let StmtKind::Class(c) = &mut s.kind
            && let Some(&cid) = a.class_names.get(&c.name.name)
            && let Some(p) = plans.get(&cid)
        {
            rewrite_class(c, p);
        }
    }
    plans.len()
}

/// How a class is used.
#[derive(Default)]
struct Uses {
    constructions: usize,
    /// Used as a value (reflection, `class`): constructions the rewrite cannot see.
    escapes: bool,
    arities: HashSet<usize>,
}

struct Sites<'a> {
    a: &'a Analysis,
    /// Class references in an allowed position (callee, static access, `instanceof`).
    ok: HashSet<NodeId>,
    uses: HashMap<ClassId, Uses>,
}

impl Sites<'_> {
    fn class_of(&self, e: &Expr) -> Option<ClassId> {
        match self.a.bindings.get(&NodeId::of(e)) {
            Some(Binding::Class(c)) => Some(*c),
            _ => None,
        }
    }
}

impl VisitMut for Sites<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        match &e.kind {
            ExprKind::Call { callee, args } => {
                if let Some(c) = self.class_of(callee) {
                    self.ok.insert(NodeId::of(&**callee));
                    let u = self.uses.entry(c).or_default();
                    u.constructions += 1;
                    u.arities.insert(args.len());
                }
            }
            ExprKind::Member { object, .. } => {
                if self.class_of(object).is_some() {
                    self.ok.insert(NodeId::of(&**object));
                }
            }
            ExprKind::Binary {
                op: BinaryOp::Instanceof,
                right,
                ..
            } if self.class_of(right).is_some() => {
                self.ok.insert(NodeId::of(&**right));
            }
            _ => {}
        }
        match self.a.bindings.get(&NodeId::of(&*e)) {
            Some(Binding::Class(c)) if !self.ok.contains(&NodeId::of(&*e)) => {
                self.uses.entry(*c).or_default().escapes = true;
            }
            Some(Binding::ThisClass(c)) => {
                self.uses.entry(*c).or_default().escapes = true;
            }
            _ => {}
        }
        walk_expr(self, e);
    }
}

/// Classes without constructor whose initialisers run no user code: constructing one from an
/// initialiser runs nothing of ours.
fn trivial_classes(program: &Program, a: &Analysis) -> HashSet<ClassId> {
    let mut out = HashSet::new();
    for s in &program.statements {
        let StmtKind::Class(c) = &s.kind else {
            continue;
        };
        let Some(&cid) = a.class_names.get(&c.name.name) else {
            continue;
        };
        let info = &a.classes[cid];
        if info.parent.is_some() || info.builtin_parent.is_some() {
            continue;
        }
        let ok = c.members.iter().all(|m| match &m.kind {
            MemberKind::Constructor { .. } => false,
            MemberKind::Field { init: Some(e), .. } if m.static_span.is_none() => {
                runs_no_user_code(a, e, &HashSet::new())
            }
            _ => true,
        });
        if ok {
            out.insert(cid);
        }
    }
    out
}

/// No call of user code, no assignment (library functions without function arguments and
/// constructions of `trivial` classes allowed); lambda bodies are not run.
fn runs_no_user_code(a: &Analysis, e: &Expr, trivial: &HashSet<ClassId>) -> bool {
    struct Check<'a> {
        a: &'a Analysis,
        trivial: &'a HashSet<ClassId>,
        ok: bool,
    }
    impl VisitMut for Check<'_> {
        fn visit_expr(&mut self, e: &mut Expr) {
            match &e.kind {
                ExprKind::Lambda(_) | ExprKind::Function(_) => return,
                ExprKind::Call { callee, args } => {
                    let fine = match self.a.bindings.get(&NodeId::of(&**callee)) {
                        Some(Binding::Class(c)) => self.trivial.contains(c),
                        Some(Binding::System(_)) => args.iter().all(|x| {
                            !matches!(x.kind, ExprKind::Lambda(_) | ExprKind::Function(_))
                                && !matches!(
                                    self.a.types.get(&NodeId::of(x)),
                                    Some(leekscript_analysis::Type::Function(_))
                                )
                        }),
                        _ => false,
                    };
                    if !fine {
                        self.ok = false;
                    }
                }
                ExprKind::Binary { op, .. } if is_assign(*op) => self.ok = false,
                ExprKind::Unary {
                    op: UnaryOp::PreInc | UnaryOp::PreDec,
                    ..
                }
                | ExprKind::Postfix { .. } => self.ok = false,
                _ => {}
            }
            walk_expr(self, e);
        }
    }
    let mut c = Check {
        a,
        trivial,
        ok: true,
    };
    let mut e = e.clone();
    c.visit_expr(&mut e);
    c.ok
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

/// Pure: literals, statics, globals, constants, operators (no division when `may_fail` is
/// false), ternaries, array and map literals, and the parameters in `params`.
fn pure(a: &Analysis, e: &Expr, params: &HashSet<String>, may_fail: bool) -> bool {
    use BinaryOp::*;
    let p = |x: &Expr| pure(a, x, params, may_fail);
    match &e.kind {
        ExprKind::Number(_) | ExprKind::String(_) | ExprKind::Bool(_) | ExprKind::Null => true,
        ExprKind::Ident(n) => match a.bindings.get(&NodeId::of(e)) {
            Some(Binding::Local(_)) => params.contains(n),
            Some(Binding::StaticField(..) | Binding::Global(_) | Binding::Constant(_)) => true,
            _ => false,
        },
        ExprKind::Member { object, .. } => matches!(
            a.bindings.get(&NodeId::of(&**object)),
            Some(Binding::Class(_))
        ),
        ExprKind::Paren(x) => p(x),
        ExprKind::Unary { op, operand, .. } => {
            matches!(
                op,
                UnaryOp::Not | UnaryOp::Neg | UnaryOp::BitNot | UnaryOp::NotKeyword
            ) && p(operand)
        }
        ExprKind::Binary {
            op, left, right, ..
        } => {
            !is_assign(*op)
                && (may_fail || !matches!(op, Div | IntDiv | Mod))
                && p(left)
                && p(right)
        }
        ExprKind::Ternary {
            cond,
            then,
            otherwise,
        } => p(cond) && p(then) && p(otherwise),
        ExprKind::Array(xs) => xs.iter().all(p),
        ExprKind::Map(es) => es.iter().all(|m| p(&m.key) && p(&m.value)),
        _ => false,
    }
}

struct Plan {
    /// Field → value over the parameters.
    moved: HashMap<String, Expr>,
    params: Vec<Param>,
    /// Statements left in the constructor (`None`: removed).
    rest: Option<Vec<Stmt>>,
}

fn plan(
    a: &Analysis,
    c: &ClassDecl,
    cid: ClassId,
    u: &Uses,
    trivial: &HashSet<ClassId>,
) -> Option<Plan> {
    let ctors: Vec<_> = c
        .members
        .iter()
        .filter_map(|m| match &m.kind {
            MemberKind::Constructor { params, body } => Some((params, body)),
            _ => None,
        })
        .collect();
    let [(params, body)] = ctors.as_slice() else {
        return None;
    };
    if params
        .iter()
        .any(|p| p.default.is_some() || p.reference.is_some())
        || u.arities.iter().any(|&n| n != params.len())
    {
        return None;
    }
    let names: HashSet<String> = params.iter().map(|p| p.name.name.clone()).collect();
    let mut fields: HashMap<String, (Option<&Expr>, bool)> = HashMap::new();
    for m in &c.members {
        match &m.kind {
            MemberKind::Field { name, init, .. } => {
                if name.name.starts_with("__lsx") {
                    return None;
                }
                if m.static_span.is_none() {
                    fields.insert(name.name.clone(), (init.as_ref(), m.final_span.is_some()));
                }
            }
            MemberKind::Method { name, .. } if name.name.starts_with("__lsx") => return None,
            _ => {}
        }
    }
    // The leading field assignments.
    let mut moved: HashMap<String, Expr> = HashMap::new();
    let mut taken = 0;
    for s in &body.statements {
        let StmtKind::Expr(Expr {
            kind:
                ExprKind::Binary {
                    op: BinaryOp::Assign,
                    left,
                    right,
                    ..
                },
            ..
        }) = &s.kind
        else {
            break;
        };
        let field = match &left.kind {
            ExprKind::Member { object, name, .. } if matches!(object.kind, ExprKind::This) => {
                name.name.clone()
            }
            ExprKind::Ident(n) => match a.bindings.get(&NodeId::of(&**left)) {
                Some(Binding::Field(k, _)) if *k == cid => n.clone(),
                _ => break,
            },
            _ => break,
        };
        let Some((default, _)) = fields.get(&field) else {
            break;
        };
        if moved.contains_key(&field)
            || !pure(a, right, &names, true)
            || default.is_some_and(|d| !pure(a, d, &HashSet::new(), false))
        {
            break;
        }
        moved.insert(field, (**right).clone());
        taken += 1;
    }
    if moved.is_empty() {
        return None;
    }
    // Initialisers that stay run while the statics are set: no user code.
    for (f, (init, _)) in &fields {
        if !moved.contains_key(f)
            && let Some(d) = init
            && !runs_no_user_code(a, d, trivial)
        {
            return None;
        }
    }
    let rest = body.statements[taken..].to_vec();
    // Per construction: 2 per assignment saved; 1 per argument stored, the call (1 from
    // outside), the constructor's arguments when it stays.
    let saving = 2 * moved.len() as i64
        - params.len() as i64
        - 1
        - if rest.is_empty() {
            0
        } else {
            params.len() as i64
        };
    if saving < MIN_SAVING {
        return None;
    }
    Some(Plan {
        moved,
        params: (*params).clone(),
        rest: (!rest.is_empty()).then_some(rest),
    })
}

struct Rewrite<'a> {
    a: &'a Analysis,
    plans: &'a HashMap<ClassId, Plan>,
    class: Vec<ClassId>,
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
        // `new E(args)`: the `new` goes with the call.
        let target = match &e.kind {
            ExprKind::Unary {
                op: UnaryOp::New,
                operand,
                ..
            } => match &operand.kind {
                ExprKind::Call { callee, .. } => self.class_call(callee),
                _ => None,
            },
            ExprKind::Call { callee, .. } => self.class_call(callee),
            _ => None,
        };
        if let Some(cid) = target {
            let kind = std::mem::replace(&mut e.kind, ExprKind::Null);
            let call = match kind {
                ExprKind::Unary { operand, .. } => operand.kind,
                k => k,
            };
            let ExprKind::Call { args, .. } = call else {
                unreachable!()
            };
            let inside = self.class.last() == Some(&cid);
            let callee = if inside {
                id(MAKE)
            } else {
                member(id(&self.a.classes[cid].name), MAKE)
            };
            e.kind = ExprKind::Call {
                callee: Box::new(callee),
                args,
            };
        }
        walk_expr(self, e);
    }
}

impl Rewrite<'_> {
    fn class_call(&self, callee: &Expr) -> Option<ClassId> {
        match self.a.bindings.get(&NodeId::of(callee)) {
            Some(Binding::Class(c)) if self.plans.contains_key(c) => Some(*c),
            _ => None,
        }
    }
}

/// Parameters replaced by the statics holding the arguments.
struct ToStatics<'a> {
    class: &'a str,
    params: &'a HashMap<String, usize>,
}

impl VisitMut for ToStatics<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &e.kind
            && let Some(&i) = self.params.get(n)
        {
            *e = member(id(self.class), &arg_static(i));
            return;
        }
        walk_expr(self, e);
    }
}

fn rewrite_class(c: &mut ClassDecl, p: &Plan) {
    let class = c.name.name.clone();
    let k = || id(&class);
    let index: HashMap<String, usize> = p
        .params
        .iter()
        .enumerate()
        .map(|(i, x)| (x.name.name.clone(), i))
        .collect();
    for m in &mut c.members {
        match &mut m.kind {
            MemberKind::Field { name, init, .. } if m.static_span.is_none() => {
                let Some(r) = p.moved.get(&name.name) else {
                    continue;
                };
                let mut value = r.clone();
                ToStatics {
                    class: &class,
                    params: &index,
                }
                .visit_expr(&mut value);
                *init = Some(value);
            }
            MemberKind::Constructor { body, .. } => {
                body.statements = p.rest.clone().unwrap_or_default();
            }
            _ => {}
        }
    }
    if p.rest.is_none() {
        c.members
            .retain(|m| !matches!(m.kind, MemberKind::Constructor { .. }));
    }
    // Statics and the factory.
    let mut added = Vec::new();
    let mut body = Vec::new();
    for (i, x) in p.params.iter().enumerate() {
        added.push(static_field(&arg_static(i), x.ty.clone(), None));
        body.push(assign(member(k(), &arg_static(i)), id(&x.name.name)));
    }
    let args = if p.rest.is_some() {
        p.params.iter().map(|x| id(&x.name.name)).collect()
    } else {
        Vec::new()
    };
    // `E()` is `new E()` (same cost).
    body.push(stmt(StmtKind::Return(ReturnStmt {
        optional: false,
        value: Some(expr(ExprKind::Call {
            callee: Box::new(k()),
            args,
        })),
    })));
    let params = p
        .params
        .iter()
        .map(|x| Param {
            ty: x.ty.clone(),
            reference: None,
            name: x.name.clone(),
            default: None,
            span: Span::default(),
        })
        .collect();
    added.push(ClassMember {
        annotations: Vec::new(),
        access: None,
        static_span: Some(Span::default()),
        final_span: None,
        kind: MemberKind::Method {
            ret: None,
            name: ident(MAKE),
            params,
            guard: None,
            body: Block {
                statements: body,
                span: Span::default(),
            },
        },
        span: Span::default(),
    });
    added.append(&mut c.members);
    c.members = added;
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

fn stmt(kind: StmtKind) -> Stmt {
    Stmt {
        kind,
        span: Span::default(),
    }
}

fn assign(l: Expr, r: Expr) -> Stmt {
    stmt(StmtKind::Expr(expr(ExprKind::Binary {
        op: BinaryOp::Assign,
        op_span: Span::default(),
        left: Box::new(l),
        right: Box::new(r),
    })))
}

fn static_field(name: &str, ty: Option<TypeExpr>, value: Option<Expr>) -> ClassMember {
    ClassMember {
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
    }
}
