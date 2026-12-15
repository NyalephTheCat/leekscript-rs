//! Constant propagation, then folding.
//!
//! Reading a variable or a `static final` field is free and so is a literal, but arithmetic
//! on them is not: the reference compiler folds only `if` conditions (leekwars-bloom
//! `docs/bench.md` Q3, Q8: `K * 2` costs 2, `y * 2 + 1` 3 against 0 for a literal). This pass
//! replaces by their literal
//! - the reads of a local initialised with a literal and never written: declared once in its
//!   function (the program's top-level code, a function, a method; lambdas belong to the
//!   function they are in), never assigned, incremented or passed by reference there. Its
//!   declaration is removed (1 operation) once no read of it remains, as is that of a local
//!   never written nor read whose initialiser has no effect ([`crate::shake`]);
//! - `C.NAME` for a public `static final NAME = literal` of class `C`, and `NAME` in the
//!   methods of `C` that declare no local of that name,
//!
//! then folds the result ([`crate::define::fold_value`]: arithmetic, then the conditions and
//! `if` statements it decides; not at the top level, where splicing an `if` would change
//! the program's result, and where `if (true)` costs nothing anyway).
//!
//! Only reads whose literal cannot change what the compiler checks are replaced: operands of
//! operators (numbers in arithmetic, strings in `+` and equality, booleans in logic, `null` in
//! equality and `??`), conditions, and integer indexes. A literal elsewhere (an argument, an
//! initialiser, an array element) is checked against declared types in LeekScript 5 where the
//! variable (`any`) is not, and some functions read a literal argument at compile time
//! (`fileRead`). A typed declaration is taken only when the literal already has its type.
//!
//! Version 4 quirk kept: a local `x` shares its compiled name with a field `u_x` (the reference
//! prefixes user names with `u_`), so `x` is left alone when the program has a `u_x`.

use std::collections::{HashMap, HashSet};

use leekscript_syntax::ast::*;
use leekscript_syntax::span::Span;

use crate::define::Fold;
use crate::visit::*;

/// Rounds of propagation and folding (a folded initialiser makes a new constant).
const ROUNDS: usize = 4;

/// Propagates and folds constants in `program`; returns the number of reads replaced, of
/// declarations removed and of expressions folded.
pub fn run(program: &mut Program) -> usize {
    let mut total = 0;
    for _ in 0..ROUNDS {
        let n = round(program);
        if n == 0 {
            break;
        }
        total += n;
    }
    total
}

/// What the whole program tells about names.
struct Context {
    /// `static final` literals: (class, field) → (literal, public).
    statics: HashMap<(String, String), (Expr, bool)>,
    classes: HashSet<String>,
    /// Every name met (identifiers, fields, methods), for the `u_` quirk.
    names: HashSet<String>,
    /// Names read inside functions and classes (top-level variables they may see).
    inner: HashSet<String>,
    /// The program calls `getUsedRAM`: removing declarations would show.
    measures_ram: bool,
}

fn round(program: &mut Program) -> usize {
    let cx = context(program);
    let mut n = 0;
    // The top-level code: its statements other than functions and classes.
    {
        let mut top: Vec<&mut Stmt> = program
            .statements
            .iter_mut()
            .filter(|s| !matches!(s.kind, StmtKind::Function(_) | StmtKind::Class(_)))
            .collect();
        let mut c = Collect::default();
        for s in top.iter_mut() {
            c.visit_stmt(s);
        }
        let mut dead = if cx.measures_ram {
            HashMap::new()
        } else {
            c.dead(&cx)
        };
        dead.retain(|name, _| !cx.inner.contains(name));
        let mut candidates = c.candidates(&cx);
        candidates.retain(|name, _| !cx.inner.contains(name));
        let mut sub = Substitute::new(candidates, &cx, None);
        for s in top.iter_mut() {
            sub.visit_stmt(s);
        }
        dead.extend(sub.locals);
        let mut unused = Unused::new(dead);
        for s in top.iter_mut() {
            unused.visit_stmt(s);
        }
        unused.unused();
        for s in top.iter_mut() {
            unused.visit_stmt(s);
        }
        n += sub.count + unused.count;
    }
    for s in &mut program.statements {
        match &mut s.kind {
            StmtKind::Function(f) => {
                n += unit(&f.params, &mut f.body, &cx, None);
            }
            StmtKind::Class(c) => {
                let name = c.name.name.clone();
                for m in &mut c.members {
                    match &mut m.kind {
                        MemberKind::Method { params, body, .. }
                        | MemberKind::Constructor { params, body } => {
                            n += unit(params, body, &cx, Some(&name));
                        }
                        MemberKind::Field { init: Some(e), .. } => {
                            let mut sub = Substitute::new(HashMap::new(), &cx, None);
                            sub.visit_expr(e);
                            n += sub.count;
                        }
                        MemberKind::Field { .. } => {}
                    }
                }
            }
            _ => {}
        }
    }
    program
        .statements
        .retain(|s| !matches!(s.kind, StmtKind::Empty));
    let mut fold = Fold {
        arith: true,
        folded: 0,
    };
    walk_program(&mut fold, program);
    n + fold.folded
}

fn unit(params: &[Param], body: &mut Block, cx: &Context, class: Option<&str>) -> usize {
    let mut c = Collect::default();
    for p in params {
        c.declare(&p.name.name);
    }
    c.visit_block(body);
    let declared: HashSet<String> = c.decls.keys().cloned().collect();
    let mut dead = if cx.measures_ram {
        HashMap::new()
    } else {
        c.dead(cx)
    };
    let mut sub = Substitute::new(c.candidates(cx), cx, class.map(|k| (k, declared)));
    sub.visit_block(body);
    dead.extend(sub.locals);
    let mut unused = Unused::new(dead);
    unused.visit_block(body);
    unused.unused();
    unused.visit_block(body);
    sub.count + unused.count
}

fn context(program: &mut Program) -> Context {
    let mut statics = HashMap::new();
    let mut classes = HashSet::new();
    let mut names = Names::default();
    for s in &mut program.statements {
        match &mut s.kind {
            StmtKind::Class(c) => {
                classes.insert(c.name.name.clone());
                for m in &c.members {
                    match &m.kind {
                        MemberKind::Field { ty, name, init } => {
                            names.all.insert(name.name.clone());
                            if let Some(e) = init
                                && m.static_span.is_some()
                                && m.final_span.is_some()
                                && scalar(e)
                                && fits(ty.as_ref(), e)
                            {
                                let public = !matches!(
                                    m.access,
                                    Some((Access::Private | Access::Protected, _))
                                );
                                statics.insert(
                                    (c.name.name.clone(), name.name.clone()),
                                    (e.clone(), public),
                                );
                            }
                        }
                        MemberKind::Method { name, .. } => {
                            names.all.insert(name.name.clone());
                        }
                        MemberKind::Constructor { .. } => {}
                    }
                }
                names.inner = true;
                walk_stmt(&mut names, s);
                names.inner = false;
            }
            StmtKind::Function(_) => {
                names.inner = true;
                walk_stmt(&mut names, s);
                names.inner = false;
            }
            _ => walk_stmt(&mut names, s),
        }
    }
    Context {
        statics,
        classes,
        measures_ram: names.all.contains("getUsedRAM"),
        names: names.all,
        inner: names.in_functions,
    }
}

#[derive(Default)]
struct Names {
    all: HashSet<String>,
    in_functions: HashSet<String>,
    inner: bool,
}

impl VisitMut for Names {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &e.kind {
            self.all.insert(n.clone());
            if self.inner {
                self.in_functions.insert(n.clone());
            }
        }
        walk_expr(self, e);
    }
}

/// A literal worth substituting (numbers but big integers, strings, booleans, `null`).
fn scalar(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Number(n) => !matches!(n.value, NumberValue::BigInteger(_)),
        ExprKind::String(_) | ExprKind::Bool(_) | ExprKind::Null => true,
        _ => false,
    }
}

/// Whether the literal `e` already has the declared type `ty` (no conversion at the store).
fn fits(ty: Option<&TypeExpr>, e: &Expr) -> bool {
    let Some(t) = ty else {
        return true;
    };
    let TypeKind::Named(name) = &t.kind else {
        return false;
    };
    matches!(
        (name.as_str(), &e.kind),
        ("any", _)
            | (
                "integer",
                ExprKind::Number(NumberLit {
                    value: NumberValue::Integer(_),
                    ..
                })
            )
            | (
                "real",
                ExprKind::Number(NumberLit {
                    value: NumberValue::Real(_),
                    ..
                })
            )
            | ("string", ExprKind::String(_))
            | ("boolean", ExprKind::Bool(_))
    )
}

/// Declarations and writes of a function's names.
#[derive(Default)]
struct Collect {
    decls: HashMap<String, usize>,
    written: HashSet<String>,
    /// Locals declared with a literal: name → literal.
    literal: HashMap<String, Expr>,
    /// Locals declared without a value or with one whose evaluation has no effect.
    pure: HashSet<String>,
}

impl Collect {
    fn declare(&mut self, name: &str) {
        *self.decls.entry(name.to_string()).or_default() += 1;
    }

    /// Locals never written whose declaration has no effect: removed when nothing reads them.
    fn dead(&self, cx: &Context) -> HashMap<String, Expr> {
        self.pure
            .iter()
            .filter(|n| {
                self.decls.get(*n) == Some(&1)
                    && !self.written.contains(*n)
                    && !cx.names.contains(&format!("u_{n}"))
            })
            .map(|n| {
                (
                    n.clone(),
                    Expr {
                        kind: ExprKind::Null,
                        span: Span::empty(0),
                    },
                )
            })
            .collect()
    }

    fn candidates(self, cx: &Context) -> HashMap<String, Expr> {
        let Collect {
            decls,
            written,
            literal,
            ..
        } = self;
        literal
            .into_iter()
            .filter(|(n, _)| {
                decls.get(n) == Some(&1)
                    && !written.contains(n)
                    && !cx.names.contains(&format!("u_{n}"))
            })
            .collect()
    }
}

/// The variable an assignment, increment or reference writes.
fn written_name(e: &Expr) -> Option<&str> {
    let target = match &e.kind {
        ExprKind::Binary { op, left, .. } if op.is_assignment() => left,
        ExprKind::Unary {
            op: UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::Ref,
            operand,
            ..
        }
        | ExprKind::Postfix { operand, .. } => operand,
        _ => return None,
    };
    let mut t = &**target;
    while let ExprKind::Paren(x) = &t.kind {
        t = x;
    }
    match &t.kind {
        ExprKind::Ident(n) => Some(n),
        _ => None,
    }
}

impl VisitMut for Collect {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &s.kind {
            StmtKind::Var(d) => {
                for i in &d.items {
                    self.declare(&i.name.name);
                    let ty = match &d.kind {
                        DeclKind::Var(_) => None,
                        DeclKind::Typed(t) => Some(t),
                    };
                    if let Some(e) = &i.init
                        && scalar(e)
                        && fits(ty, e)
                    {
                        self.literal.insert(i.name.name.clone(), e.clone());
                    }
                    // A typed declaration converts its value (and may fail).
                    let quiet = match &i.init {
                        None => true,
                        Some(e) if ty.is_none() => crate::shake::pure(e),
                        Some(e) => scalar(e) && fits(ty, e),
                    };
                    if quiet {
                        self.pure.insert(i.name.name.clone());
                    }
                }
            }
            StmtKind::For(f) => self.declare(&f.binding.name.name),
            StmtKind::ForIn(f) => {
                self.declare(&f.value.name.name);
                if let Some(k) = &f.key {
                    self.declare(&k.name.name);
                }
            }
            StmtKind::ForIt(_) => self.declare("it"),
            StmtKind::Function(f) => self.declare(&f.name.name),
            StmtKind::Global(g) => {
                for i in &g.items {
                    self.declare(&i.name.name);
                }
            }
            // Exported: visible to the program's functions and to other modules.
            StmtKind::Export(ExportDecl::Decl(d)) => {
                if let StmtKind::Var(v) = &d.kind {
                    for i in &v.items {
                        self.written.insert(i.name.name.clone());
                    }
                }
            }
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let Some(n) = written_name(e) {
            self.written.insert(n.to_string());
        }
        match &e.kind {
            ExprKind::Function(f) => {
                for p in &f.params {
                    self.declare(&p.name.name);
                }
            }
            ExprKind::Lambda(l) => {
                for p in &l.params {
                    self.declare(&p.name.name);
                }
            }
            _ => {}
        }
        walk_expr(self, e);
    }
}

/// Where a literal may replace a read: what kinds of literal (see the module documentation).
#[derive(Clone, Copy)]
struct Slot {
    number: bool,
    string: bool,
    boolean: bool,
    null: bool,
}

const NUMBER: Slot = Slot {
    number: true,
    string: false,
    boolean: false,
    null: false,
};
const ANY: Slot = Slot {
    number: true,
    string: true,
    boolean: true,
    null: true,
};

impl Slot {
    fn takes(self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Number(_) => self.number,
            ExprKind::String(_) => self.string,
            ExprKind::Bool(_) => self.boolean,
            ExprKind::Null => self.null,
            _ => false,
        }
    }

    fn of_binary(op: BinaryOp) -> Option<Slot> {
        use BinaryOp::*;
        Some(match op {
            Mul | Div | IntDiv | Mod | Sub | Shl | Shr | UShr | Lt | Le | Gt | Ge | BitAnd
            | BitXor | BitOr => NUMBER,
            Add => Slot {
                string: true,
                ..NUMBER
            },
            Eq | Ne | StrictEq | StrictNe => ANY,
            And | Or | Xor => Slot {
                boolean: true,
                ..NUMBER
            },
            Coalesce => Slot {
                null: true,
                ..NUMBER
            },
            _ => return None,
        })
    }
}

struct Substitute<'a> {
    /// Locals to replace.
    locals: HashMap<String, Expr>,
    /// The candidates declared in each enclosing scope (innermost last).
    scopes: Vec<HashSet<String>>,
    cx: &'a Context,
    /// In a method: its class and the names its body declares.
    class: Option<(&'a str, HashSet<String>)>,
    count: usize,
}

impl<'a> Substitute<'a> {
    fn new(
        locals: HashMap<String, Expr>,
        cx: &'a Context,
        class: Option<(&'a str, HashSet<String>)>,
    ) -> Self {
        Substitute {
            locals,
            scopes: vec![HashSet::new()],
            cx,
            class,
            count: 0,
        }
    }

    fn visible(&self, n: &str) -> bool {
        self.scopes.iter().any(|s| s.contains(n))
    }

    /// The literal `e` reads, if it is a constant.
    fn constant(&self, e: &Expr) -> Option<Expr> {
        match &e.kind {
            ExprKind::Paren(x) => self.constant(x),
            ExprKind::Ident(n) => {
                if self.visible(n) {
                    return self.locals.get(n).cloned();
                }
                let (class, declared) = self.class.as_ref()?;
                if declared.contains(n) {
                    return None;
                }
                self.cx
                    .statics
                    .get(&(class.to_string(), n.clone()))
                    .map(|(e, _)| e.clone())
            }
            ExprKind::Member {
                object,
                name,
                optional: false,
            } => {
                let ExprKind::Ident(c) = &object.kind else {
                    return None;
                };
                if !self.cx.classes.contains(c) || self.visible(c) {
                    return None;
                }
                let (e, public) = self.cx.statics.get(&(c.clone(), name.name.clone()))?;
                (*public || self.class.as_ref().is_some_and(|(k, _)| k == c)).then(|| e.clone())
            }
            _ => None,
        }
    }

    /// Replaces `e` by its constant when `slot` takes it.
    fn slot(&mut self, e: &mut Expr, slot: Slot) {
        if let Some(c) = self.constant(e)
            && slot.takes(&c)
        {
            *e = Expr {
                kind: c.kind,
                span: e.span,
            };
            self.count += 1;
        }
    }

    fn condition(&mut self, e: &mut Expr) {
        self.slot(e, ANY);
    }
}

impl VisitMut for Substitute<'_> {
    fn visit_block(&mut self, b: &mut Block) {
        self.scopes.push(HashSet::new());
        walk_block(self, b);
        self.scopes.pop();
    }

    fn visit_body(&mut self, b: &mut Body) {
        self.scopes.push(HashSet::new());
        walk_body(self, b);
        self.scopes.pop();
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &mut s.kind {
            StmtKind::If(i) => self.condition(&mut i.cond),
            StmtKind::While(w) => self.condition(&mut w.cond),
            StmtKind::DoWhile(w) => self.condition(&mut w.cond),
            StmtKind::For(f) => self.condition(&mut f.cond),
            _ => {}
        }
        walk_stmt(self, s);
        if let StmtKind::Var(d) = &s.kind {
            let scope = self.scopes.last_mut().expect("a scope");
            for i in &d.items {
                if self.locals.contains_key(&i.name.name) {
                    scope.insert(i.name.name.clone());
                }
            }
        }
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        match &mut e.kind {
            ExprKind::Binary {
                op, left, right, ..
            } => {
                if let Some(slot) = Slot::of_binary(*op) {
                    self.slot(left, slot);
                    self.slot(right, slot);
                }
            }
            ExprKind::Unary { op, operand, .. } => match op {
                UnaryOp::Neg | UnaryOp::BitNot => self.slot(operand, NUMBER),
                UnaryOp::Not | UnaryOp::NotKeyword => self.slot(operand, ANY),
                _ => {}
            },
            ExprKind::Ternary { cond, .. } => self.condition(cond),
            ExprKind::Index { index, .. } => self.slot(index, NUMBER),
            _ => {}
        }
        walk_expr(self, e);
    }
}

/// Removes the declarations of replaced locals no read refers to any more.
struct Unused {
    locals: HashMap<String, Expr>,
    /// First pass: names still read.
    read: HashSet<String>,
    /// Second pass: the declarations to remove.
    unused: Option<HashSet<String>>,
    count: usize,
}

impl Unused {
    fn new(locals: HashMap<String, Expr>) -> Self {
        Unused {
            locals,
            read: HashSet::new(),
            unused: None,
            count: 0,
        }
    }

    fn unused(&mut self) {
        self.unused = Some(
            self.locals
                .keys()
                .filter(|n| !self.read.contains(*n))
                .cloned()
                .collect(),
        );
    }
}

impl VisitMut for Unused {
    fn visit_block(&mut self, b: &mut Block) {
        walk_block(self, b);
        b.statements.retain(|s| !matches!(s.kind, StmtKind::Empty));
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        walk_stmt(self, s);
        let Some(unused) = &self.unused else {
            return;
        };
        if let StmtKind::Var(d) = &mut s.kind {
            let before = d.items.len();
            d.items.retain(|i| !unused.contains(&i.name.name));
            self.count += before - d.items.len();
            if d.items.is_empty() {
                s.kind = StmtKind::Empty;
            }
        }
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if self.unused.is_none()
            && let ExprKind::Ident(n) = &e.kind
            && self.locals.contains_key(n)
        {
            self.read.insert(n.clone());
        }
        walk_expr(self, e);
    }
}
