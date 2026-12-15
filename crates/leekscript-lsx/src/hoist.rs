//! Field reads hoisted out of loops.
//!
//! Reading `o.f` (or the implicit `f` of `this`) costs 1 each time (operations spec §2.2); a
//! local costs nothing. A loop whose body reads a field `f` that nothing in the loop can change
//! gets `var __lsxF<n> = …` (2: declaration and read) before it, and its reads replaced by the
//! local:
//!
//! - `this.f` / `f` in an instance method: `T __lsxF<n>_f = this.f`, `T` the field's declared
//!   type (static types are kept);
//! - `o.f` of a local `o` typed `C` or `C | null`, `f` a declared field that is not a
//!   container: `var __lsxF<n>_o_f = o?.f` (null-safe: same cost, no early error), when the
//!   loop neither assigns nor declares `o` nor, if it calls user code, can reassign it through
//!   a closure capturing it.
//!
//! The field cannot change in the loop when the loop writes no field named `f` (any object:
//! `x.f = …`, `f++`, compound assignments) and either calls no user code (functions, methods,
//! closures, library functions taking callbacks) or `f` is written nowhere outside constructors.
//! Reads inside lambdas and nested functions stay reads (they may run after the loop), as do
//! reads of a `for … in` iterable (evaluated once) and v2–4 reads masked by a Java variable.
//!
//! Hoisting pays only when the reads run: a field is hoisted when at least one read is sure to
//! run every iteration (not under a branch, `&&` `||` `??`, an inner loop, or after a
//! `continue`/`break`/`return`) or it is read in the loop's condition — and not in a `for`
//! whose literal bounds run it at most twice, unless read twice per iteration.

use std::collections::{HashMap, HashSet};

use leekscript_analysis::{Analysis, Binding, ClassId, NodeId};
use leekscript_syntax::Program;
use leekscript_syntax::Span;
use leekscript_syntax::ast::*;

use crate::visit::{
    VisitMut, walk_block, walk_body, walk_expr, walk_member, walk_program, walk_stmt,
};

/// Reads sure to run every iteration needed to hoist (2 once against 1 per read per
/// iteration).
pub const MIN_UNCONDITIONAL: usize = 1;

/// Library functions taking a callback (they run user code).
const CALLBACK_WORDS: &[&str] = &[
    "Map",
    "Filter",
    "Iter",
    "Fold",
    "Sort",
    "Some",
    "Every",
    "Find",
    "Partition",
    "map",
    "filter",
    "iter",
    "fold",
    "some",
    "every",
    "find",
    "partition",
    "sort",
];

/// Hoists the reads; the number of fields hoisted.
pub fn run(program: &mut Program, a: &Analysis) -> usize {
    let written_outside_ctors = written_fields(program, a);
    let mut plan = Planner {
        a,
        written_outside_ctors: &written_outside_ctors,
        class: None,
        field_types: HashMap::new(),
        in_method: false,
        hoisted: HashSet::new(),
        replace: HashMap::new(),
        insert: HashMap::new(),
        counter: 0,
    };
    walk_program(&mut plan, program);
    let n = plan.counter;
    if n == 0 {
        return 0;
    }
    let mut ap = Apply {
        replace: plan.replace,
    };
    walk_program(&mut ap, program);
    let mut ins = Insert {
        insert: plan.insert,
    };
    walk_program(&mut ins, program);
    // Loops at the top level.
    ins.splice(&mut program.statements);
    n
}

/// Field names written outside constructors (anywhere in the program).
fn written_fields(program: &mut Program, a: &Analysis) -> HashSet<String> {
    struct W<'a> {
        a: &'a Analysis,
        out: HashSet<String>,
        /// Inside a constructor (outside its nested functions): writes to its own object do
        /// not count (the object is not yet visible to a loop of another method).
        in_ctor: bool,
    }
    impl VisitMut for W<'_> {
        fn visit_member(&mut self, m: &mut ClassMember) {
            let saved = self.in_ctor;
            self.in_ctor = matches!(m.kind, MemberKind::Constructor { .. });
            walk_member(self, m);
            self.in_ctor = saved;
        }
        fn visit_expr(&mut self, e: &mut Expr) {
            if matches!(e.kind, ExprKind::Lambda(_) | ExprKind::Function(_)) {
                let saved = self.in_ctor;
                self.in_ctor = false;
                walk_expr(self, e);
                self.in_ctor = saved;
                return;
            }
            for t in targets(e) {
                if self.in_ctor && own_field(self.a, t) {
                    continue;
                }
                if let Some(f) = field_target(self.a, t) {
                    self.out.insert(f);
                }
            }
            walk_expr(self, e);
        }
    }
    let mut w = W {
        a,
        out: HashSet::new(),
        in_ctor: false,
    };
    walk_program(&mut w, program);
    w.out
}

/// Places `e` assigns.
fn targets(e: &Expr) -> Vec<&Expr> {
    match &e.kind {
        ExprKind::Binary { op, left, .. } if is_assign(*op) => vec![left],
        ExprKind::Unary {
            op: UnaryOp::PreInc | UnaryOp::PreDec,
            operand,
            ..
        }
        | ExprKind::Postfix {
            op: PostfixOp::Inc | PostfixOp::Dec,
            operand,
            ..
        } => vec![operand],
        _ => Vec::new(),
    }
}

/// Whether a place is a field of `this` (`this.f`, implicit `f`).
fn own_field(a: &Analysis, t: &Expr) -> bool {
    match &t.kind {
        ExprKind::Paren(x) => own_field(a, x),
        ExprKind::Member { object, .. } => matches!(object.kind, ExprKind::This),
        ExprKind::Ident(_) => matches!(a.bindings.get(&NodeId::of(t)), Some(Binding::Field(..))),
        _ => false,
    }
}

/// The field name a place writes (`x.f`, implicit `f`).
fn field_target(a: &Analysis, t: &Expr) -> Option<String> {
    match &t.kind {
        ExprKind::Paren(x) => field_target(a, x),
        ExprKind::Member { name, .. } => Some(name.name.clone()),
        ExprKind::Ident(n) => match a.bindings.get(&NodeId::of(t)) {
            Some(Binding::Field(..)) => Some(n.clone()),
            _ => None,
        },
        _ => None,
    }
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

/// Reads of a field in a loop.
#[derive(Default)]
struct Reads {
    nodes: Vec<NodeId>,
    /// In the loop's condition (evaluated every iteration and once more).
    in_cond: usize,
    /// In the body, evaluated every iteration (not under a condition or in an inner loop).
    unconditional: usize,
}

/// What a loop does, for the fields it reads.
#[derive(Default)]
struct LoopFacts {
    /// Reads of `this.f` / implicit `f` (receiver `None`) and `o.f` of a local `o` (outside
    /// nested functions): (receiver, field) → (nodes, reads in the condition).
    reads: HashMap<(Option<String>, String), Reads>,
    /// Locals assigned in the loop.
    assigned: HashSet<String>,
    /// Names declared in the loop (its own variables included).
    declared: HashSet<String>,
    /// Receivers captured by closures (a call may reassign them).
    captured: HashSet<String>,
    /// Field names written anywhere in the loop.
    written: HashSet<String>,
    /// The loop may run user code.
    calls_user: bool,
}

struct Scan<'a> {
    a: &'a Analysis,
    facts: LoopFacts,
    /// Depth of nested functions (their reads are not replaced; their writes count).
    nested: usize,
    in_cond: bool,
    /// In an expression evaluated once (a `for … in` iterable).
    once: bool,
    /// Depth of conditional parts (branches, right operands of `&&` `||` `??`, inner loop
    /// bodies).
    conditional: usize,
    /// Depth of loops (the scanned one is 1).
    loops: usize,
    /// An exit of the iteration (`continue`, `break`, `return`) was seen: what follows may
    /// not run.
    exited: bool,
    skip: &'a HashSet<NodeId>,
}

impl Scan<'_> {
    fn read(&mut self, e: &Expr) -> Option<(Option<String>, String)> {
        // v2–4: a read masked by a Java variable of the reference reads that variable (it
        // depends on where it stands).
        if self.a.java_shadow.contains_key(&NodeId::of(e)) {
            return None;
        }
        match &e.kind {
            ExprKind::Ident(n) => match self.a.bindings.get(&NodeId::of(e)) {
                Some(Binding::Field(..)) => Some((None, n.clone())),
                _ => None,
            },
            ExprKind::Member {
                object,
                name,
                optional: false,
            } if matches!(object.kind, ExprKind::Ident(_)) => {
                let ExprKind::Ident(o) = &object.kind else {
                    return None;
                };
                let Some(Binding::Local(v)) = self.a.bindings.get(&NodeId::of(&**object)) else {
                    return None;
                };
                let c = instance_class(self.a.types.get(&NodeId::of(&**object))?)?;
                // A declared field that is not a container (an untyped local holding a
                // container would be checked when given to typed code in v5).
                let declared = self.a.class_chain(c).into_iter().find_map(|k| {
                    self.a.classes[k]
                        .fields
                        .iter()
                        .find(|f| f.name == name.name)
                        .map(|f| f.declared.clone())
                })?;
                if declared.as_ref().is_some_and(is_container) {
                    return None;
                }
                if self.a.vars[*v].captured {
                    self.facts.captured.insert(o.clone());
                }
                Some((Some(o.clone()), name.name.clone()))
            }
            ExprKind::Member {
                object,
                name,
                optional: false,
            } if matches!(object.kind, ExprKind::This) => {
                // A field (not a method value).
                match self.a.types.get(&NodeId::of(e)) {
                    Some(leekscript_analysis::Type::Function(_)) => None,
                    _ => Some((None, name.name.clone())),
                }
            }
            _ => None,
        }
    }

    fn calls_user(&self, e: &Expr) -> bool {
        let ExprKind::Call { callee, args } = &e.kind else {
            return false;
        };
        let system_name = match &callee.kind {
            ExprKind::Ident(n) => match self.a.bindings.get(&NodeId::of(&**callee)) {
                Some(Binding::System(_)) => Some(n.as_str()),
                _ => None,
            },
            ExprKind::Member { object, name, .. } => {
                match self.a.bindings.get(&NodeId::of(&**object)) {
                    Some(Binding::BuiltinClass(_)) => Some(name.name.as_str()),
                    _ => None,
                }
            }
            _ => None,
        };
        // User functions, methods, closures and classes (`new C()` is `new` over the call
        // `C()`: constructors and field initialisers run user code).
        let Some(name) = system_name else {
            return true;
        };
        let callback = CALLBACK_WORDS.iter().any(|w| name.contains(w));
        callback
            || args.iter().any(|x| {
                matches!(x.kind, ExprKind::Lambda(_) | ExprKind::Function(_))
                    || matches!(
                        self.a.types.get(&NodeId::of(x)),
                        Some(leekscript_analysis::Type::Function(_))
                    )
            })
    }
}

impl VisitMut for Scan<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        self.expr(e);
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &s.kind {
            StmtKind::Var(d) => {
                for i in &d.items {
                    self.facts.declared.insert(i.name.name.clone());
                }
            }
            StmtKind::For(f) => {
                self.facts.declared.insert(f.binding.name.name.clone());
            }
            StmtKind::ForIn(f) => {
                self.facts.declared.insert(f.value.name.name.clone());
                if let Some(k) = &f.key {
                    self.facts.declared.insert(k.name.name.clone());
                }
            }
            StmtKind::ForIt(_) => {
                self.facts.declared.insert("it".into());
            }
            StmtKind::Function(f) => {
                self.facts.declared.insert(f.name.name.clone());
            }
            _ => {}
        }
        let inner = matches!(
            s.kind,
            StmtKind::While(_) | StmtKind::For(_) | StmtKind::DoWhile(_) | StmtKind::ForIn(_)
        ) && self.loops > 0;
        if matches!(
            s.kind,
            StmtKind::While(_) | StmtKind::For(_) | StmtKind::DoWhile(_) | StmtKind::ForIn(_)
        ) {
            self.loops += 1;
        }
        // An inner loop: all of it may run any number of times, or not at all.
        if inner {
            self.conditional += 1;
        }
        self.scan_stmt(s);
        match s.kind {
            StmtKind::Return(_) => self.exited = true,
            StmtKind::Break | StmtKind::Continue if self.loops == 1 => self.exited = true,
            _ => {}
        }
        if inner {
            self.conditional -= 1;
        }
        if matches!(
            s.kind,
            StmtKind::While(_) | StmtKind::For(_) | StmtKind::DoWhile(_) | StmtKind::ForIn(_)
        ) {
            self.loops -= 1;
        }
    }
}

impl Scan<'_> {
    fn scan_stmt(&mut self, s: &mut Stmt) {
        match &mut s.kind {
            StmtKind::If(i) => {
                self.visit_expr(&mut i.cond);
                self.conditional += 1;
                self.visit_body(&mut i.then_body);
                if let Some(e) = &mut i.else_branch {
                    match &mut e.kind {
                        ElseKind::If(next) => {
                            let mut st = Stmt {
                                kind: StmtKind::If(std::mem::replace(
                                    next,
                                    IfStmt {
                                        cond: Expr {
                                            kind: ExprKind::Null,
                                            span: Span::default(),
                                        },
                                        then_body: Body::Empty(Span::default()),
                                        else_branch: None,
                                    },
                                )),
                                span: e.span,
                            };
                            self.visit_stmt(&mut st);
                            let StmtKind::If(back) = st.kind else {
                                unreachable!()
                            };
                            *next = back;
                        }
                        ElseKind::Else(b) => self.visit_body(b),
                    }
                }
                self.conditional -= 1;
            }
            StmtKind::While(w) => {
                let c = self.in_cond;
                self.in_cond = true;
                self.visit_expr(&mut w.cond);
                self.in_cond = c;
                self.visit_body(&mut w.body);
            }
            StmtKind::For(f) => {
                self.visit_expr(&mut f.init);
                let c = self.in_cond;
                self.in_cond = true;
                self.visit_expr(&mut f.cond);
                self.visit_expr(&mut f.incr);
                self.in_cond = c;
                self.visit_body(&mut f.body);
            }
            StmtKind::ForIn(f) => {
                // The iterable is evaluated once: its reads are not repeated.
                let once = self.once;
                self.once = true;
                self.visit_expr(&mut f.iterable);
                self.once = once;
                self.visit_body(&mut f.body);
            }
            StmtKind::DoWhile(d) => {
                self.visit_body(&mut d.body);
                let c = self.in_cond;
                self.in_cond = true;
                self.visit_expr(&mut d.cond);
                self.in_cond = c;
            }
            _ => walk_stmt(self, s),
        }
    }

    /// Visits `x` as a conditional part.
    fn conditional_expr(&mut self, x: &mut Expr) {
        self.conditional += 1;
        self.visit_expr(x);
        self.conditional -= 1;
    }
}

impl Scan<'_> {
    fn expr(&mut self, e: &mut Expr) {
        for t in targets(e) {
            if let Some(f) = field_target(self.a, t) {
                self.facts.written.insert(f);
            } else if let ExprKind::Ident(n) = &t.kind {
                self.facts.assigned.insert(n.clone());
            }
        }
        if let ExprKind::Unary {
            op: UnaryOp::Ref,
            operand,
            ..
        } = &e.kind
            && let ExprKind::Ident(n) = &operand.kind
        {
            self.facts.assigned.insert(n.clone());
        }
        if self.calls_user(e) {
            self.facts.calls_user = true;
        }
        if matches!(e.kind, ExprKind::Lambda(_) | ExprKind::Function(_)) {
            self.nested += 1;
            walk_expr(self, e);
            self.nested -= 1;
            return;
        }
        if self.nested == 0
            && !self.once
            && !self.skip.contains(&NodeId::of(&*e))
            && let Some(f) = self.read(e)
        {
            let r = self.facts.reads.entry(f).or_default();
            r.nodes.push(NodeId::of(&*e));
            if self.in_cond {
                r.in_cond += 1;
            } else if self.conditional == 0 && !self.exited {
                r.unconditional += 1;
            }
        }
        match &mut e.kind {
            ExprKind::Ternary {
                cond,
                then,
                otherwise,
            } => {
                self.visit_expr(cond);
                self.conditional_expr(then);
                self.conditional_expr(otherwise);
            }
            ExprKind::Binary {
                op: BinaryOp::And | BinaryOp::Or | BinaryOp::Coalesce,
                left,
                right,
                ..
            } => {
                self.visit_expr(left);
                self.conditional_expr(right);
            }
            _ => walk_expr(self, e),
        }
    }
}

struct Planner<'a> {
    a: &'a Analysis,
    written_outside_ctors: &'a HashSet<String>,
    class: Option<ClassId>,
    /// Instance fields of the current class (with parents): name → declared type.
    field_types: HashMap<String, Option<TypeExpr>>,
    in_method: bool,
    /// Reads already replaced by an outer loop's hoist.
    hoisted: HashSet<NodeId>,
    replace: HashMap<NodeId, String>,
    insert: HashMap<NodeId, Vec<Stmt>>,
    counter: usize,
}

impl VisitMut for Planner<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &mut s.kind {
            StmtKind::Class(c) => {
                let saved = (self.class, std::mem::take(&mut self.field_types));
                self.class = self.a.class_names.get(&c.name.name).copied();
                for m in &c.members {
                    if let MemberKind::Field { ty, name, .. } = &m.kind
                        && m.static_span.is_none()
                    {
                        self.field_types.insert(name.name.clone(), ty.clone());
                    }
                }
                // Inherited fields: hoisted untyped is not safe (types); skip them.
                walk_stmt(self, s);
                self.class = saved.0;
                self.field_types = saved.1;
                return;
            }
            StmtKind::While(_) | StmtKind::For(_) | StmtKind::DoWhile(_) | StmtKind::ForIn(_) => {
                let mut scan = Scan {
                    a: self.a,
                    facts: LoopFacts::default(),
                    nested: 0,
                    in_cond: false,
                    once: false,
                    conditional: 0,
                    loops: 0,
                    exited: false,
                    skip: &self.hoisted,
                };
                scan.visit_stmt(s);
                let facts = scan.facts;
                // A read per iteration pays from three iterations on.
                let short = short_for(s);
                let mut decls = Vec::new();
                let mut fields: Vec<_> = facts.reads.into_iter().collect();
                fields.sort_by(|x, y| x.0.cmp(&y.0));
                for ((receiver, f), r) in fields {
                    // 2 once against 1 per read: reads sure to run each iteration (or in the
                    // condition) pay; others only with an unconditional one and enough of them.
                    let pays = r.unconditional >= MIN_UNCONDITIONAL
                        || r.in_cond >= 1
                        || (r.unconditional >= 1 && r.nodes.len() >= 3);
                    if facts.written.contains(&f)
                        || (facts.calls_user && self.written_outside_ctors.contains(&f))
                        || !pays
                        || (short && r.nodes.len() < 2 && r.in_cond == 0)
                    {
                        continue;
                    }
                    let nodes = r.nodes;
                    let (local, d) = match &receiver {
                        None => {
                            // `this`: in instance methods, typed like the field.
                            let Some(ty) = self.field_types.get(&f).filter(|_| self.in_method)
                            else {
                                continue;
                            };
                            self.counter += 1;
                            let local = format!("__lsxF{}_{f}", self.counter);
                            let d = decl(&local, ty.clone(), &f);
                            (local, d)
                        }
                        Some(o) => {
                            // A local not changed by the loop; `o?.f` (null-safe, same cost).
                            if facts.assigned.contains(o)
                                || facts.declared.contains(o)
                                || (facts.calls_user && facts.captured.contains(o))
                            {
                                continue;
                            }
                            self.counter += 1;
                            let local = format!("__lsxF{}_{o}_{f}", self.counter);
                            let d = decl_of_local(&local, o, &f);
                            (local, d)
                        }
                    };
                    for n in &nodes {
                        self.replace.insert(*n, local.clone());
                        self.hoisted.insert(*n);
                    }
                    decls.push(d);
                }
                if !decls.is_empty() {
                    self.insert.insert(NodeId::of(&*s), decls);
                }
                walk_stmt(self, s);
                return;
            }
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        let saved = self.in_method;
        self.in_method = m.static_span.is_none() && matches!(m.kind, MemberKind::Method { .. });
        walk_member(self, m);
        self.in_method = saved;
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        // Loops of nested functions run in another frame (and `this` may differ in a
        // function expression): not planned.
        if matches!(e.kind, ExprKind::Lambda(_) | ExprKind::Function(_)) {
            let saved = self.in_method;
            self.in_method = false;
            walk_expr(self, e);
            self.in_method = saved;
            return;
        }
        walk_expr(self, e);
    }
}

/// The class of a type `C` or `C | null`.
fn instance_class(t: &leekscript_analysis::Type) -> Option<ClassId> {
    use leekscript_analysis::Type;
    match t {
        Type::Instance(c) => Some(*c),
        Type::Union(list) => {
            let mut rest = list.iter().filter(|x| **x != Type::Null);
            match (rest.next(), rest.next()) {
                (Some(Type::Instance(c)), None) => Some(*c),
                _ => None,
            }
        }
        _ => None,
    }
}

/// A `for` loop running at most twice by its literal bounds (`for (var i = a; i < b; …)`):
/// a hoisted read (2) would not pay.
fn short_for(s: &Stmt) -> bool {
    let StmtKind::For(f) = &s.kind else {
        return false;
    };
    let int = |e: &Expr| match &e.kind {
        ExprKind::Number(NumberLit {
            value: NumberValue::Integer(i),
            ..
        }) => Some(*i),
        _ => None,
    };
    let Some(a) = int(&f.init) else {
        return false;
    };
    match &f.cond.kind {
        ExprKind::Binary {
            op: op @ (BinaryOp::Lt | BinaryOp::Le),
            left,
            right,
            ..
        } if matches!(&left.kind, ExprKind::Ident(n) if *n == f.binding.name.name) => {
            int(right).is_some_and(|b| b - a + i64::from(*op == BinaryOp::Le) <= 2)
        }
        _ => false,
    }
}

fn is_container(t: &leekscript_analysis::Type) -> bool {
    use leekscript_analysis::Type;
    match t {
        Type::Array(_) | Type::Map(..) | Type::Set(_) => true,
        Type::Union(list) => list.iter().any(is_container),
        _ => false,
    }
}

/// `var local = o?.f`.
fn decl_of_local(local: &str, o: &str, field: &str) -> Stmt {
    let span = Span::default();
    Stmt {
        kind: StmtKind::Var(VarDecl {
            annotations: Vec::new(),
            kind: DeclKind::Var(span),
            items: vec![VarItem {
                name: Ident {
                    name: local.into(),
                    span,
                },
                init: Some(Expr {
                    kind: ExprKind::Member {
                        object: Box::new(Expr {
                            kind: ExprKind::Ident(o.into()),
                            span,
                        }),
                        name: Ident {
                            name: field.into(),
                            span,
                        },
                        optional: true,
                    },
                    span,
                }),
                span,
            }],
        }),
        span,
    }
}

fn decl(local: &str, ty: Option<TypeExpr>, field: &str) -> Stmt {
    let span = Span::default();
    Stmt {
        kind: StmtKind::Var(VarDecl {
            annotations: Vec::new(),
            kind: match ty {
                Some(t) => DeclKind::Typed(t),
                None => DeclKind::Var(span),
            },
            items: vec![VarItem {
                name: Ident {
                    name: local.into(),
                    span,
                },
                init: Some(Expr {
                    kind: ExprKind::Member {
                        object: Box::new(Expr {
                            kind: ExprKind::This,
                            span,
                        }),
                        name: Ident {
                            name: field.into(),
                            span,
                        },
                        optional: false,
                    },
                    span,
                }),
                span,
            }],
        }),
        span,
    }
}

struct Apply {
    replace: HashMap<NodeId, String>,
}

impl VisitMut for Apply {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let Some(local) = self.replace.remove(&NodeId::of(&*e)) {
            e.kind = ExprKind::Ident(local);
            return;
        }
        walk_expr(self, e);
    }
}

struct Insert {
    insert: HashMap<NodeId, Vec<Stmt>>,
}

impl Insert {
    fn splice(&mut self, statements: &mut Vec<Stmt>) {
        if !statements
            .iter()
            .any(|s| self.insert.contains_key(&NodeId::of(s)))
        {
            return;
        }
        let old = std::mem::take(statements);
        let ids: Vec<NodeId> = old.iter().map(NodeId::of).collect();
        for (s, id) in old.into_iter().zip(ids) {
            if let Some(d) = self.insert.remove(&id) {
                statements.extend(d);
            }
            statements.push(s);
        }
    }
}

impl VisitMut for Insert {
    fn visit_block(&mut self, b: &mut Block) {
        walk_block(self, b);
        self.splice(&mut b.statements);
    }

    fn visit_body(&mut self, b: &mut Body) {
        walk_body(self, b);
        if let Body::Single(s) = b
            && self.insert.contains_key(&NodeId::of(&**s))
        {
            let span = s.span;
            let Body::Single(s) = std::mem::replace(b, Body::Empty(span)) else {
                unreachable!()
            };
            let mut statements = vec![*s];
            self.splice(&mut statements);
            *b = Body::Block(Block { statements, span });
        }
    }
}
