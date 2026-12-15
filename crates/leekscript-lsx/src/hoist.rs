//! Field reads of `this` hoisted out of loops.
//!
//! Reading `this.f` (or the implicit `f`) costs 1 each time (operations spec §2.2); a local
//! costs nothing. In an instance method, a loop whose body reads a field `f` that nothing in the
//! loop can change gets `T __lsxF<n> = this.f` (2: declaration and read) before it, with `T`
//! the field's declared type (static types are kept), and its reads replaced by the local.
//!
//! The field cannot change in the loop when the loop writes no field named `f` (any object:
//! `x.f = …`, `f++`, compound assignments) and either calls no user code (functions, methods,
//! closures, library functions taking callbacks) or `f` is written nowhere outside constructors.
//! `this` is never null: the early read raises nothing. Reads inside lambdas and nested
//! functions stay reads (they may run after the loop). Hoisted only when the loop reads the
//! field at least twice per iteration, or once in its condition.

use std::collections::{HashMap, HashSet};

use leekscript_analysis::{Analysis, Binding, ClassId, NodeId};
use leekscript_syntax::Program;
use leekscript_syntax::Span;
use leekscript_syntax::ast::*;

use crate::visit::{
    VisitMut, walk_block, walk_body, walk_expr, walk_member, walk_program, walk_stmt,
};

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

/// What a loop does, for the fields of `this`.
#[derive(Default)]
struct LoopFacts {
    /// Reads of `this.f` / implicit `f` (outside nested functions): field → (nodes, reads in
    /// the condition).
    reads: HashMap<String, (Vec<NodeId>, usize)>,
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
    skip: &'a HashSet<NodeId>,
}

impl Scan<'_> {
    fn read(&mut self, e: &Expr) -> Option<String> {
        match &e.kind {
            ExprKind::Ident(n) => match self.a.bindings.get(&NodeId::of(e)) {
                Some(Binding::Field(..)) => Some(n.clone()),
                _ => None,
            },
            ExprKind::Member {
                object,
                name,
                optional: false,
            } if matches!(object.kind, ExprKind::This) => {
                // A field (not a method value).
                match self.a.types.get(&NodeId::of(e)) {
                    Some(leekscript_analysis::Type::Function(_)) => None,
                    _ => Some(name.name.clone()),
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
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &mut s.kind {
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

    fn visit_expr(&mut self, e: &mut Expr) {
        for t in targets(e) {
            if let Some(f) = field_target(self.a, t) {
                self.facts.written.insert(f);
            }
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
            && !self.skip.contains(&NodeId::of(&*e))
            && let Some(f) = self.read(e)
        {
            let r = self.facts.reads.entry(f).or_default();
            r.0.push(NodeId::of(&*e));
            if self.in_cond {
                r.1 += 1;
            }
        }
        walk_expr(self, e);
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
            StmtKind::While(_) | StmtKind::For(_) | StmtKind::DoWhile(_) | StmtKind::ForIn(_)
                if self.in_method =>
            {
                let mut scan = Scan {
                    a: self.a,
                    facts: LoopFacts::default(),
                    nested: 0,
                    in_cond: false,
                    skip: &self.hoisted,
                };
                scan.visit_stmt(s);
                let facts = scan.facts;
                let mut decls = Vec::new();
                let mut fields: Vec<_> = facts.reads.into_iter().collect();
                fields.sort_by(|x, y| x.0.cmp(&y.0));
                for (f, (nodes, in_cond)) in fields {
                    let Some(ty) = self.field_types.get(&f) else {
                        continue;
                    };
                    if facts.written.contains(&f)
                        || (facts.calls_user && self.written_outside_ctors.contains(&f))
                        || (nodes.len() < 2 && in_cond == 0)
                    {
                        continue;
                    }
                    self.counter += 1;
                    let local = format!("__lsxF{}_{f}", self.counter);
                    for n in &nodes {
                        self.replace.insert(*n, local.clone());
                        self.hoisted.insert(*n);
                    }
                    decls.push(decl(&local, ty.clone(), &f));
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
