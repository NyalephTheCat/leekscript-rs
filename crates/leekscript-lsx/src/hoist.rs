//! Repeated reads cached in locals: out of loops, and across runs of statements.
//!
//! A read costs each time it runs (operations spec §2.2): `o.f` (or the implicit `f` of
//! `this`) 1, `count(a)` 1, `a[i]` 1 (2 for a map); a local costs nothing. A cached value
//! costs its declaration (1) and one read. The values cached:
//!
//! - `this.f` / `f` in an instance method: `T __lsxF<n>_f = this.f`, `T` the field's declared
//!   type (static types are kept);
//! - `o.f` of a local `o` typed `C` or `C | null`, `f` a declared field that is not a
//!   container: `var __lsxF<n>_o_f = o?.f` (null-safe: same cost, no early error);
//! - `count(a)` (v5 `Array.count(a)`) of a local array: `var __lsxN<n>_count_a = count(a)`;
//! - `a[i]` of a local array or map, `i` a local or a literal: `var __lsxI<n>_a_i = a[i]`;
//! - `Lsx.T[i]` of a build-time table (never written: it changes only with `i`):
//!   `var __lsxT<n>_T = Lsx.T[i]`.
//!
//! A value does not change while its locals are not assigned nor redeclared (nor reassigned
//! through a closure capturing them, when user code runs), and:
//! - a field `f`: no field named `f` is written (any object: `x.f = …`, `f++`, compound
//!   assignments), and no user code runs (functions, methods, closures, library functions
//!   taking callbacks) or `f` is written nowhere outside constructors;
//! - `count(a)`: no container may be resized (no library mutator, no index write into a map
//!   or an untyped container — v4+ array writes out of bounds fail —, no compound assignment
//!   of what may be a container: `b += x` appends to `b` in place) and no user code runs;
//! - `a[i]`: no container content may change (any index write, mutators) and no user code
//!   runs.
//!
//! (The output tidying names them after the part following the number where that name is free:
//! `count_a`, `a_i`, `band_3`.)
//!
//! **Loops** — a value the loop does not change, read at least once per iteration for sure
//! (not under a branch, `&&` `||` `??`, an inner loop, or after a `continue`/`break`/`return`)
//! or in the loop's condition, is declared before the loop (not in a `for` whose literal
//! bounds run it at most twice, unless read twice per iteration). Not array reads: before the
//! loop, out of bounds, they would fail where the loop might not have read them.
//!
//! **Statement runs** — in a statement list (a single statement included), the statements
//! between two that may change a value form a run; a run reading it enough (the reads sure to
//! run after its first statement pay for the declaration, and all of them save) declares it
//! before its first reading statement. An array read is cached only when its first read is
//! sure to run, so a failing read fails at the same statement.
//!
//! Reads inside lambdas and nested functions stay reads (they may run later), as do reads of a
//! `for … in` iterable (evaluated once) and v2–4 reads masked by a Java variable.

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

/// What a cached value reads.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
enum Key {
    /// `this.f` / implicit `f`.
    Own(String),
    /// `o.f` of a local `o` of a class type (`f` declared, not a container).
    Field(String, String),
    /// `count(o)` of a local array `o`.
    Count(String),
    /// `o[i]` of a local array (`false`) or map (`true`) `o`, `i` a local or a literal.
    Index(String, IndexKey, bool),
    /// `Lsx.T[i]`: a build-time table ([`crate::autocomptime`]: never written), `i` a local
    /// or a literal; a map when `true`.
    Table(String, IndexKey, bool),
}

#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
enum IndexKey {
    Local(String),
    Int(i64),
    Str(String),
}

impl Key {
    /// Locals the value depends on.
    fn locals(&self) -> Vec<&str> {
        match self {
            Key::Own(_) => Vec::new(),
            Key::Field(o, _) | Key::Count(o) => vec![o],
            Key::Index(o, IndexKey::Local(i), _) => vec![o, i],
            Key::Index(o, ..) => vec![o],
            Key::Table(_, IndexKey::Local(i), _) => vec![i],
            Key::Table(..) => Vec::new(),
        }
    }

    /// Operations of one read.
    fn cost(&self) -> usize {
        match self {
            Key::Index(_, _, true) | Key::Table(_, _, true) => 2,
            _ => 1,
        }
    }

    /// A read may raise an error (out of bounds): it cannot run earlier than it would.
    fn may_fail(&self) -> bool {
        matches!(self, Key::Index(_, _, false) | Key::Table(_, _, false))
    }

    /// The name of the local holding the value.
    fn local(&self, n: usize) -> String {
        match self {
            Key::Own(f) => format!("__lsxF{n}_{f}"),
            Key::Field(o, f) => format!("__lsxF{n}_{o}_{f}"),
            Key::Count(o) => format!("__lsxN{n}_count_{o}"),
            Key::Index(o, IndexKey::Local(i), _) => format!("__lsxI{n}_{o}_{i}"),
            Key::Index(o, IndexKey::Int(i), _) => format!("__lsxI{n}_{o}_{}", i.unsigned_abs()),
            Key::Index(o, IndexKey::Str(k), _) => {
                let k: String = k
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                format!("__lsxI{n}_{o}_{k}")
            }
            Key::Table(t, ..) => format!("__lsxT{n}_{t}"),
        }
    }
}

/// Reads of a value.
#[derive(Default)]
struct Reads {
    nodes: Vec<NodeId>,
    /// In a loop's condition (evaluated every iteration and once more).
    in_cond: usize,
    /// Sure to run (every iteration of the scanned loop, or each time the scanned statement
    /// runs): not under a condition, in an inner loop or after an exit.
    unconditional: usize,
    /// Whether the first read is sure to run.
    first_unconditional: bool,
    /// A copy of the first read (the declaration's initialiser).
    sample: Option<Expr>,
}

/// What a loop or a statement does, for the values it reads.
#[derive(Default)]
struct Facts {
    reads: HashMap<Key, Reads>,
    /// Locals assigned.
    assigned: HashSet<String>,
    /// Names declared (a loop's own variables included).
    declared: HashSet<String>,
    /// Locals captured by closures (a call may reassign them).
    captured: HashSet<String>,
    /// Field names written (any object).
    written: HashSet<String>,
    /// The size of a container may change (library mutators, writes into maps or untyped
    /// containers, compound assignments of containers).
    resized: bool,
    /// The contents of a container may change (`resized`, any index write).
    contents: bool,
    /// May run user code.
    calls_user: bool,
    /// May leave (`return`, or `break`/`continue` of the enclosing loop).
    exits: bool,
}

impl Facts {
    /// Whether the value of `key` may change (or its locals be other variables).
    fn changes(&self, key: &Key, written_outside_ctors: &HashSet<String>) -> bool {
        key.locals().into_iter().any(|o| {
            self.assigned.contains(o)
                || self.declared.contains(o)
                || (self.calls_user && self.captured.contains(o))
        }) || match key {
            Key::Own(f) | Key::Field(_, f) => {
                self.written.contains(f) || (self.calls_user && written_outside_ctors.contains(f))
            }
            Key::Count(_) => self.resized || self.calls_user,
            Key::Index(..) => self.contents || self.calls_user,
            Key::Table(..) => false,
        }
    }
}

struct Scan<'a> {
    a: &'a Analysis,
    facts: Facts,
    /// Depth of nested functions (their reads are not replaced; their writes count).
    nested: usize,
    in_cond: bool,
    /// In an expression evaluated once (a `for … in` iterable).
    once: bool,
    /// Depth of conditional parts (branches, right operands of `&&` `||` `??`, inner loop
    /// bodies).
    conditional: usize,
    /// Depth of loops (the scanned one is 1; 1 from the start for a statement of a list).
    loops: usize,
    /// An exit (`continue`, `break`, `return`) was seen: what follows may not run.
    exited: bool,
    skip: &'a HashSet<NodeId>,
}

impl<'a> Scan<'a> {
    fn new(a: &'a Analysis, skip: &'a HashSet<NodeId>, loops: usize) -> Self {
        Scan {
            a,
            facts: Facts::default(),
            nested: 0,
            in_cond: false,
            once: false,
            conditional: 0,
            loops,
            exited: false,
            skip,
        }
    }

    /// A local variable: its name (recorded as captured when it is).
    fn local(&mut self, e: &Expr) -> Option<String> {
        let ExprKind::Ident(o) = &e.kind else {
            return None;
        };
        let Some(Binding::Local(v)) = self.a.bindings.get(&NodeId::of(e)) else {
            return None;
        };
        if self.a.vars[*v].captured {
            self.facts.captured.insert(o.clone());
        }
        Some(o.clone())
    }

    fn read(&mut self, e: &Expr) -> Option<Key> {
        use leekscript_analysis::Type;
        // v2–4: a read masked by a Java variable of the reference reads that variable (it
        // depends on where it stands).
        if self.a.java_shadow.contains_key(&NodeId::of(e)) {
            return None;
        }
        match &e.kind {
            ExprKind::Ident(n) => match self.a.bindings.get(&NodeId::of(e)) {
                Some(Binding::Field(..)) => Some(Key::Own(n.clone())),
                _ => None,
            },
            ExprKind::Member {
                object,
                name,
                optional: false,
            } if matches!(object.kind, ExprKind::Ident(_)) => {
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
                let o = self.local(object)?;
                Some(Key::Field(o, name.name.clone()))
            }
            ExprKind::Member {
                object,
                name,
                optional: false,
            } if matches!(object.kind, ExprKind::This) => {
                // A field (not a method value).
                match self.a.types.get(&NodeId::of(e)) {
                    Some(Type::Function(_)) => None,
                    _ => Some(Key::Own(name.name.clone())),
                }
            }
            // `count(o)`, v5 `Array.count(o)`.
            ExprKind::Call { callee, args }
                if args.len() == 1 && self.system_name(callee) == Some("count") =>
            {
                match self.a.types.get(&NodeId::of(&args[0]))? {
                    Type::Array(_) => Some(Key::Count(self.local(&args[0])?)),
                    _ => None,
                }
            }
            ExprKind::Index {
                target,
                index,
                optional: false,
            } if let ExprKind::Member { object, name, .. } = &target.kind
                && matches!(&object.kind, ExprKind::Ident(c) if c == crate::comptime::CLASS) =>
            {
                let map = matches!(
                    self.a.types.get(&NodeId::of(&**target)),
                    Some(Type::Map(..))
                );
                let i = match &index.kind {
                    ExprKind::Number(NumberLit {
                        value: NumberValue::Integer(i),
                        ..
                    }) => IndexKey::Int(*i),
                    ExprKind::String(s) => IndexKey::Str(s.value.clone()),
                    _ => IndexKey::Local(self.local(index)?),
                };
                Some(Key::Table(name.name.clone(), i, map))
            }
            ExprKind::Index {
                target,
                index,
                optional: false,
            } => {
                let map = match self.a.types.get(&NodeId::of(&**target))? {
                    Type::Array(_) => false,
                    Type::Map(..) => true,
                    _ => return None,
                };
                let i = match &index.kind {
                    ExprKind::Number(NumberLit {
                        value: NumberValue::Integer(i),
                        ..
                    }) => IndexKey::Int(*i),
                    ExprKind::String(s) => IndexKey::Str(s.value.clone()),
                    _ => IndexKey::Local(self.local(index)?),
                };
                let o = self.local(target)?;
                Some(Key::Index(o, i, map))
            }
            _ => None,
        }
    }

    /// The name of a library function called (functions, v5 static methods of builtin
    /// classes).
    fn system_name<'e>(&self, callee: &'e Expr) -> Option<&'e str> {
        match &callee.kind {
            ExprKind::Ident(n) => match self.a.bindings.get(&NodeId::of(callee)) {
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
        }
    }

    fn calls_user(&self, e: &Expr) -> bool {
        let ExprKind::Call { callee, args } = &e.kind else {
            return false;
        };
        // User functions, methods, closures and classes (`new C()` is `new` over the call
        // `C()`: constructors and field initialisers run user code).
        let Some(name) = self.system_name(callee) else {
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

    /// Records what an expression changes in containers.
    fn container_writes(&mut self, e: &Expr) {
        use leekscript_analysis::Type;
        if let ExprKind::Call { callee, .. } = &e.kind
            && self
                .system_name(callee)
                .is_some_and(|n| leekscript_analysis::MUTATING.contains(&n))
        {
            self.facts.resized = true;
            self.facts.contents = true;
        }
        let compound = match &e.kind {
            ExprKind::Binary { op, .. } => is_assign(*op) && *op != BinaryOp::Assign,
            _ => false,
        };
        for t in targets(e) {
            let t = strip_paren(t);
            if let ExprKind::Index { target, .. } = &t.kind {
                self.facts.contents = true;
                // v4+: an array index write out of bounds fails; a map one adds a key.
                if !matches!(
                    self.a.types.get(&NodeId::of(&**target)),
                    Some(Type::Array(_))
                ) {
                    self.facts.resized = true;
                }
            }
            // `x += y` appends to an array in place.
            if compound
                && self
                    .a
                    .types
                    .get(&NodeId::of(t))
                    .is_none_or(may_be_container)
            {
                self.facts.resized = true;
                self.facts.contents = true;
            }
        }
    }
}

fn strip_paren(e: &Expr) -> &Expr {
    match &e.kind {
        ExprKind::Paren(x) => strip_paren(x),
        _ => e,
    }
}

/// Whether a value of type `t` may be a container (or anything).
fn may_be_container(t: &leekscript_analysis::Type) -> bool {
    use leekscript_analysis::Type;
    match t {
        Type::Int
        | Type::Real
        | Type::Big
        | Type::Bool
        | Type::Str
        | Type::Null
        | Type::Void
        | Type::Function(_)
        | Type::ClassValue(_)
        | Type::Instance(_) => false,
        Type::Union(list) => list.iter().any(may_be_container),
        _ => true,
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
        let is_loop = matches!(
            s.kind,
            StmtKind::While(_) | StmtKind::For(_) | StmtKind::DoWhile(_) | StmtKind::ForIn(_)
        );
        // An inner loop: all of it may run any number of times, or not at all.
        let inner = is_loop && self.loops > 0;
        if is_loop {
            self.loops += 1;
        }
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
        if is_loop {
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

    fn expr(&mut self, e: &mut Expr) {
        for t in targets(e) {
            if let Some(f) = field_target(self.a, t) {
                self.facts.written.insert(f);
            } else if let ExprKind::Ident(n) = &strip_paren(t).kind {
                self.facts.assigned.insert(n.clone());
            }
        }
        self.container_writes(e);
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
            && let Some(k) = self.read(e)
        {
            let sure = !self.in_cond && self.conditional == 0 && !self.exited;
            let r = self.facts.reads.entry(k).or_default();
            if r.nodes.is_empty() {
                r.first_unconditional = sure;
                r.sample = Some(e.clone());
            }
            r.nodes.push(NodeId::of(&*e));
            if self.in_cond {
                r.in_cond += 1;
            } else if sure {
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

/// A run of statements of a list where a value does not change.
struct Run {
    /// Index of its first statement reading the value.
    start: usize,
    nodes: Vec<NodeId>,
    unconditional: usize,
    first_unconditional: bool,
    sample: Option<Expr>,
    /// A statement of the run may leave: the reads after it may not run.
    exited: bool,
}

struct Planner<'a> {
    a: &'a Analysis,
    written_outside_ctors: &'a HashSet<String>,
    class: Option<ClassId>,
    /// Instance fields of the current class (with parents): name → declared type.
    field_types: HashMap<String, Option<TypeExpr>>,
    in_method: bool,
    /// Reads already replaced (by an outer loop's or block's cache).
    hoisted: HashSet<NodeId>,
    replace: HashMap<NodeId, String>,
    insert: HashMap<NodeId, Vec<Stmt>>,
    counter: usize,
}

impl Planner<'_> {
    /// The declaration caching `key` (`None`: not cached here).
    fn declare(&mut self, key: &Key, sample: Option<Expr>, nodes: &[NodeId]) -> Option<Stmt> {
        let d = match key {
            // `this`: in instance methods, typed like the field.
            Key::Own(f) => {
                let ty = self.field_types.get(f).filter(|_| self.in_method)?.clone();
                let local = key.local(self.counter + 1);
                decl(&local, ty, f)
            }
            _ => {
                let mut init = sample?;
                // `o?.f`: null-safe, same cost.
                if let ExprKind::Member { optional, .. } = &mut init.kind {
                    *optional = true;
                }
                decl_of(&key.local(self.counter + 1), init)
            }
        };
        self.counter += 1;
        let local = key.local(self.counter);
        for n in nodes {
            self.replace.insert(*n, local.clone());
            self.hoisted.insert(*n);
        }
        Some(d)
    }

    /// Caches values read in a loop that it does not change.
    fn plan_loop(&mut self, s: &mut Stmt) {
        let mut scan = Scan::new(self.a, &self.hoisted, 0);
        scan.visit_stmt(s);
        let facts = scan.facts;
        // A read per iteration pays from three iterations on.
        let short = short_for(s);
        let mut decls = Vec::new();
        let mut keys: Vec<_> = facts.reads.iter().collect();
        keys.sort_by(|x, y| x.0.cmp(y.0));
        let mut chosen = Vec::new();
        for (key, r) in keys {
            // A declaration and a read once against the reads of each iteration: reads sure
            // to run each iteration (or in the condition) pay; others only with an
            // unconditional one and enough of them.
            let pays = r.unconditional >= MIN_UNCONDITIONAL
                || r.in_cond >= 1
                || (r.unconditional >= 1 && r.nodes.len() >= 3);
            if facts.changes(key, self.written_outside_ctors)
                || !pays
                || (short && r.nodes.len() < 2 && r.in_cond == 0)
                // Read before the loop, it could fail where the loop would not run it.
                || key.may_fail()
            {
                continue;
            }
            chosen.push((key.clone(), r.sample.clone(), r.nodes.clone()));
        }
        for (key, sample, nodes) in chosen {
            if let Some(d) = self.declare(&key, sample, &nodes) {
                decls.push(d);
            }
        }
        if !decls.is_empty() {
            self.insert
                .entry(NodeId::of(&*s))
                .or_default()
                .extend(decls);
        }
    }

    /// Caches values read several times by statements of a list that do not change them.
    fn plan_list(&mut self, statements: &mut [Stmt]) {
        let mut facts = Vec::with_capacity(statements.len());
        for s in statements.iter_mut() {
            let mut scan = Scan::new(self.a, &self.hoisted, 1);
            scan.visit_stmt(s);
            let mut f = scan.facts;
            f.exits = scan.exited;
            facts.push(f);
        }
        let captured: HashSet<String> = facts
            .iter()
            .flat_map(|f| f.captured.iter().cloned())
            .collect();
        let mut keys: Vec<Key> = facts
            .iter()
            .flat_map(|f| f.reads.keys().cloned())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        keys.sort();
        let mut chosen = Vec::new();
        for key in keys {
            let mut run: Option<Run> = None;
            let mut runs = Vec::new();
            for (j, f) in facts.iter().enumerate() {
                let reassigned = f.calls_user && key.locals().iter().any(|o| captured.contains(*o));
                if reassigned || f.changes(&key, self.written_outside_ctors) {
                    runs.extend(run.take());
                    continue;
                }
                if let Some(r) = f.reads.get(&key) {
                    let run = run.get_or_insert_with(|| Run {
                        start: j,
                        nodes: Vec::new(),
                        unconditional: 0,
                        first_unconditional: r.first_unconditional,
                        sample: r.sample.clone(),
                        exited: false,
                    });
                    run.nodes.extend(&r.nodes);
                    if !run.exited {
                        run.unconditional += r.unconditional;
                    }
                }
                if f.exits
                    && let Some(run) = &mut run
                {
                    run.exited = true;
                }
            }
            runs.extend(run);
            let c = key.cost();
            for r in runs {
                // A declaration and a read: sure to be paid back by the reads sure to run,
                // and saving on all of them.
                if r.unconditional * c > c
                    && r.nodes.len() * c > 1 + c
                    && (r.first_unconditional || !key.may_fail())
                {
                    chosen.push((key.clone(), r));
                }
            }
        }
        chosen.sort_by_key(|(k, r)| (r.start, k.clone()));
        for (key, r) in chosen {
            if let Some(d) = self.declare(&key, r.sample, &r.nodes) {
                let at = NodeId::of(&statements[r.start]);
                self.insert.entry(at).or_default().push(d);
            }
        }
    }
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
                self.plan_loop(s);
            }
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_block(&mut self, b: &mut Block) {
        self.plan_list(&mut b.statements);
        walk_block(self, b);
    }

    fn visit_body(&mut self, b: &mut Body) {
        // A single statement (`if (c) x = a[i] + a[i] + a[i]`): a list of one.
        if let Body::Single(s) = b {
            self.plan_list(std::slice::from_mut(&mut **s));
        }
        walk_body(self, b);
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        let saved = self.in_method;
        self.in_method = m.static_span.is_none() && matches!(m.kind, MemberKind::Method { .. });
        walk_member(self, m);
        self.in_method = saved;
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        // Nested functions run in another frame (and `this` may differ in a function
        // expression): no `this` field cached there.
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

/// `var local = init`.
fn decl_of(local: &str, init: Expr) -> Stmt {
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
                init: Some(init),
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
        // Taken by the statement's address before it moves out of its box.
        if let Body::Single(s) = b
            && let Some(mut statements) = self.insert.remove(&NodeId::of(&**s))
        {
            let span = s.span;
            let Body::Single(s) = std::mem::replace(b, Body::Empty(span)) else {
                unreachable!()
            };
            statements.push(*s);
            *b = Body::Block(Block { statements, span });
        }
    }
}
