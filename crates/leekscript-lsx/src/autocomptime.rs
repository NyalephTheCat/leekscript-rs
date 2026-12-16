//! Build-time evaluation found automatically ([`crate::comptime`] without the annotations).
//!
//! A user function (not annotated) is *pure* when its body (lambdas included) only uses its locals, other pure
//! functions, `@comptime` tables (`Lsx.T`) and library functions that neither depend on the
//! fight nor touch it: no global, static field, object (`new`, `this`, user methods), output,
//! clock, operation counter or random draw (the `System` functions, `rand…`, `shuffle`,
//! `arrayRandom`). Game functions do not exist at build time: evaluating them fails, and a
//! failure leaves the code as it is.
//!
//! * `global [T] X = e` with `e` pure (calls of pure functions, literals, earlier such
//!   globals), `X` never assigned (also by a loop header) nor its content written, not
//!   named like a class member or library function (the global hides them),
//!   (`X[i] = …`, `push(X, …)`: a working buffer), and only declarations before it at the top
//!   level (no code can read `X` before its declaration ran): `X` becomes the static final
//!   field `Lsx.X` of its declared type (none: `any`, as the global), initialised with its
//!   value: one operation instead of the computation (leekwars-bloom `docs/bench.md` Q6), and
//!   the reads keep their static type (the optimiser folds the scalar ones where that is
//!   safe). Values of at most [`MAX_ELEMENTS`] elements; a table is shared like the global.
//!   A global left to run time stops the evaluation of later ones only when its value calls
//!   something (that code could read them before their declarations ran).
//! * `f(…)` with `f` pure and literal arguments (or build-time scalar globals): the call
//!   becomes a static final field holding its result, of `f`'s declared return type, when
//!   that is a number, boolean, string or `null`. An array result (each call made a new one; a
//!   field is shared) only where nothing can change it: read through indexes down to a scalar
//!   (`band(3)[u][i]`) or copied (`clone(band(3)[u])`). Equal tables share one field, named
//!   after the call (`Lsx.band_3`).
//!
//! Not in strict mode (there a global or call's static type is inferred from its value).
//!
//! The fields are static final fields of a class `Lsx`, initialised in one Java method: when
//! they would come near its size limit, [`split`] spreads them over `Lsx`, `Lsx2`, …
//!
//! Each value is evaluated with the semantics of every target version (the library differs:
//! `split('hello', '')`); the versions must agree.

use std::collections::{HashMap, HashSet};

use leekscript_analysis::{Analysis, Binding, MUTATING, NodeId, analyze_program};
use leekscript_runtime::stdlib::FUNCTIONS;
use leekscript_syntax::ast::*;
use leekscript_syntax::{Span, Version};

use crate::comptime::{CLASS, evaluate_expr_in};
use crate::visit::*;

/// Largest table (elements, nested included) a global becomes automatically.
pub const MAX_ELEMENTS: usize = 5000;

/// Library functions that draw random numbers.
const RANDOM: &[&str] = &[
    "rand",
    "randInt",
    "randReal",
    "randFloat",
    "shuffle",
    "arrayShuffle",
    "arrayRandom",
    "random",
];

/// Whether library function `name` is deterministic and touches nothing outside its arguments.
fn library_ok(name: &str) -> bool {
    !RANDOM.contains(&name)
        && FUNCTIONS
            .iter()
            .find(|d| d.name == name || d.alias == Some(name))
            .is_some_and(|d| d.class != Some("System") && !RANDOM.contains(&d.name))
}

/// What a piece of code uses that purity depends on.
#[derive(Default)]
struct Uses {
    /// Not pure whatever the functions.
    impure: bool,
    /// User functions called.
    calls: HashSet<String>,
    /// Globals read.
    globals: HashSet<String>,
    /// Reads a build-time table (`Lsx.T`).
    tables: bool,
    /// Writes into a container (an element, a mutating library call).
    mutates: bool,
}

struct Scan<'a> {
    a: &'a Analysis,
    /// The host's constants: pure (their values are known).
    host: &'a HashMap<String, Expr>,
    uses: Uses,
}

impl VisitMut for Scan<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        match &e.kind {
            ExprKind::This | ExprKind::Super => self.uses.impure = true,
            ExprKind::Unary {
                op: UnaryOp::New, ..
            } => self.uses.impure = true,
            ExprKind::Ident(n) => match self.a.bindings.get(&NodeId::of(&*e)) {
                Some(Binding::Global(_)) => {
                    self.uses.globals.insert(n.clone());
                }
                Some(Binding::Function(_)) => {
                    self.uses.calls.insert(n.clone());
                }
                Some(Binding::System(f)) => {
                    if !library_ok(f) {
                        self.uses.impure = true;
                    }
                    if MUTATING.contains(&f.as_str()) {
                        self.uses.mutates = true;
                    }
                }
                Some(Binding::Local(_)) | Some(Binding::Constant(_)) => {}
                Some(Binding::Unknown) if self.host.contains_key(n) => {}
                // `Lsx` (the @comptime tables): its members are read below.
                Some(Binding::Class(_)) if n == CLASS => {}
                None => {}
                _ => self.uses.impure = true,
            },
            ExprKind::Member { object, name, .. } => {
                let lsx = matches!(&object.kind, ExprKind::Ident(n) if n == CLASS);
                self.uses.tables |= lsx;
                if MUTATING.contains(&name.name.as_str()) {
                    self.uses.mutates = true;
                }
                let builtin_class = matches!(
                    self.a.bindings.get(&NodeId::of(&**object)),
                    Some(Binding::BuiltinClass(_))
                );
                // A method of a value: a library method (no user objects exist here).
                if !lsx && !builtin_class && !library_ok(&name.name) {
                    self.uses.impure = true;
                }
                if builtin_class && !library_ok(&name.name) {
                    self.uses.impure = true;
                }
            }
            _ => {}
        }
        // Writes of anything but a local.
        let target = match &e.kind {
            ExprKind::Binary { op, left, .. } if op.is_assignment() => Some(&**left),
            ExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec,
                operand,
                ..
            }
            | ExprKind::Postfix { operand, .. } => Some(&**operand),
            _ => None,
        };
        if let Some(t) = target {
            if !matches!(t.kind, ExprKind::Ident(_)) {
                self.uses.mutates = true;
            }
            let mut root = t;
            while let ExprKind::Index { target, .. } | ExprKind::Paren(target) = &root.kind {
                root = target;
            }
            if !matches!(
                self.a.bindings.get(&NodeId::of(root)),
                Some(Binding::Local(_))
            ) {
                self.uses.impure = true;
            }
        }
        walk_expr(self, e);
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        if matches!(s.kind, StmtKind::Global(_) | StmtKind::Class(_)) {
            self.uses.impure = true;
        }
        walk_stmt(self, s);
    }
}

/// The top-level names a program declares.
fn top_names(program: &Program) -> HashSet<String> {
    let mut top = HashSet::new();
    for s in &program.statements {
        match &s.kind {
            StmtKind::Function(f) => {
                top.insert(f.name.name.clone());
            }
            StmtKind::Class(c) => {
                top.insert(c.name.name.clone());
            }
            StmtKind::Global(g) => top.extend(g.items.iter().map(|i| i.name.name.clone())),
            StmtKind::Var(v) => top.extend(v.items.iter().map(|i| i.name.name.clone())),
            _ => {}
        }
    }
    top
}

/// Replaces the host's constants by their values.
struct Hosted<'a>(&'a HashMap<String, Expr>);

impl VisitMut for Hosted<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &e.kind
            && let Some(v) = self.0.get(n)
        {
            let span = e.span;
            *e = v.clone();
            e.span = span;
            return;
        }
        walk_expr(self, e);
    }
}

fn uses_of(a: &Analysis, host: &HashMap<String, Expr>, f: impl FnOnce(&mut Scan)) -> Uses {
    let mut s = Scan {
        a,
        host,
        uses: Uses::default(),
    };
    f(&mut s);
    s.uses
}

/// The functions that write into a container, themselves or through their calls.
fn mutating(funcs: &HashMap<String, Uses>) -> HashSet<String> {
    let mut out: HashSet<String> = funcs
        .iter()
        .filter(|(_, u)| u.mutates)
        .map(|(n, _)| n.clone())
        .collect();
    loop {
        let before = out.len();
        for (n, u) in funcs {
            if u.calls.iter().any(|c| out.contains(c)) {
                out.insert(n.clone());
            }
        }
        if out.len() == before {
            return out;
        }
    }
}

/// The pure functions, given the globals already evaluated at build time. One that reads a
/// table and writes into containers (itself or through its calls) is not: it could change the
/// table, which happens at run time but not at build time.
fn pure_functions(funcs: &HashMap<String, Uses>, evaluated: &HashSet<String>) -> HashSet<String> {
    let mutating = mutating(funcs);
    let mut pure: HashSet<String> = funcs
        .iter()
        .filter(|(n, u)| {
            !u.impure
                && u.globals.is_subset(evaluated)
                && !((u.tables || !u.globals.is_empty()) && mutating.contains(*n))
        })
        .map(|(n, _)| n.clone())
        .collect();
    loop {
        let before = pure.len();
        let keep: HashSet<String> = pure
            .iter()
            .filter(|n| funcs[*n].calls.iter().all(|c| pure.contains(c)))
            .cloned()
            .collect();
        pure = keep;
        if pure.len() == before {
            return pure;
        }
    }
}

/// The globals the functions `calls` read, with those they call in turn; `None` when one of
/// them is impure (it may run code that is not known here: constructors, `this`).
fn globals_reached(
    funcs: &HashMap<String, Uses>,
    calls: &HashSet<String>,
) -> Option<HashSet<String>> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut todo: Vec<String> = calls.iter().cloned().collect();
    let mut globals = HashSet::new();
    while let Some(f) = todo.pop() {
        if !seen.insert(f.clone()) {
            continue;
        }
        let u = funcs.get(&f)?;
        if u.impure {
            return None;
        }
        globals.extend(u.globals.iter().cloned());
        todo.extend(u.calls.iter().cloned());
    }
    Some(globals)
}

fn elements(e: &Expr) -> usize {
    match &e.kind {
        ExprKind::Array(xs) => 1 + xs.iter().map(elements).sum::<usize>(),
        ExprKind::Map(entries) => {
            1 + entries
                .iter()
                .map(|m| elements(&m.key) + elements(&m.value))
                .sum::<usize>()
        }
        _ => 1,
    }
}

fn scalar_literal(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Number(n) => !matches!(n.value, NumberValue::BigInteger(_)),
        ExprKind::String(_) | ExprKind::Bool(_) | ExprKind::Null => true,
        _ => false,
    }
}

/// Evaluates what qualifies in `program` for `versions`; returns (globals, calls) replaced.
pub fn run(
    program: &mut Program,
    source: &str,
    versions: &[Version],
    host_constants: &std::collections::BTreeMap<String, String>,
) -> (usize, usize) {
    let a = analyze_program(program, source, 5, false);
    // The host's constants the program does not declare itself, as literals.
    let top = top_names(program);
    let host: HashMap<String, Expr> = host_constants
        .iter()
        .filter(|(n, _)| !top.contains(*n))
        .filter_map(|(n, v)| Some((n.clone(), crate::define::literal(v)?)))
        .collect();
    // Functions and what they use.
    let mut funcs: HashMap<String, Uses> = HashMap::new();
    let mut returns: HashMap<String, Option<TypeExpr>> = HashMap::new();
    for s in &mut program.statements {
        if let StmtKind::Function(f) = &mut s.kind {
            let name = f.name.name.clone();
            let mut uses = uses_of(&a, &host, |sc| sc.visit_block(&mut f.body));
            // An annotated function (`@profile`, …) is the author's: left as it is (`@inline`
            // changes nothing it computes). A generic one's return type is not a type outside
            // it.
            uses.impure |=
                f.annotations.iter().any(|a| a.name.name != "inline") || !f.type_params.is_empty();
            funcs.insert(name.clone(), uses);
            returns.insert(
                name,
                match &f.ret {
                    Some(ReturnSpec::Type(t)) => Some(t.clone()),
                    Some(_) => None,
                    None => None,
                },
            );
        }
    }
    let mut assigned = assigned_globals(&a, program);
    // A global hides class members and library functions of its name: without it, a bare
    // name would mean them.
    for c in &a.classes {
        for f in c.fields.iter().chain(&c.static_fields) {
            assigned.insert(f.name.clone());
        }
        for m in c.methods.iter().chain(&c.static_methods) {
            assigned.insert(m.name.clone());
        }
    }
    for f in FUNCTIONS {
        assigned.insert(f.name.to_string());
        if let Some(a) = f.alias {
            assigned.insert(a.to_string());
        }
    }
    let evaluate = |decls: &Program, e: &Expr| -> Option<Expr> {
        // The host's constants by their values (the evaluation has no host).
        let (decls, e) = if host.is_empty() {
            (decls.clone(), e.clone())
        } else {
            let mut d = decls.clone();
            let mut x = e.clone();
            let mut h = Hosted(&host);
            walk_program(&mut h, &mut d);
            h.visit_expr(&mut x);
            (d, x)
        };
        let mut out: Option<Expr> = None;
        for v in versions {
            let lit = evaluate_expr_in(&decls, &e, *v, source).ok()?;
            match &out {
                None => out = Some(lit),
                Some(o) if *o == lit => {}
                Some(_) => return None,
            }
        }
        out.filter(|l| elements(l) <= MAX_ELEMENTS)
    };
    let mut members: Vec<ClassMember> = Vec::new();
    let mut decls = Program {
        statements: program
            .statements
            .iter()
            .filter(|s| matches!(s.kind, StmtKind::Function(_) | StmtKind::Class(_)))
            .cloned()
            .collect(),
        ..program.clone()
    };
    let lsx_index = decls.statements.len();

    // 1. Globals, in order, while only declarations precede them.
    let mut evaluated: HashSet<String> = HashSet::new();
    // The globals declared so far (evaluated or not).
    let mut declared: HashSet<String> = HashSet::new();
    for i in 0..program.statements.len() {
        match &program.statements[i].kind {
            StmtKind::Function(_) | StmtKind::Class(_) | StmtKind::Empty => continue,
            StmtKind::Global(g) if g.annotations.is_empty() => {}
            _ => break,
        }
        let pure = pure_functions(&funcs, &evaluated);
        let mutating = mutating(&funcs);
        let StmtKind::Global(g) = &mut program.statements[i].kind else {
            continue;
        };
        let ty = g.ty.clone();
        let mut stop = false;
        for item in &mut g.items {
            declared.insert(item.name.name.clone());
            let Some(init) = &mut item.init else {
                continue;
            };
            let name = item.name.name.clone();
            let uses = uses_of(&a, &host, |sc| sc.visit_expr(init));
            let reads_tables = uses.tables || !uses.globals.is_empty();
            let ok = !uses.impure
                && uses.globals.is_subset(&evaluated)
                && uses.calls.iter().all(|c| pure.contains(c))
                && !(reads_tables
                    && (uses.mutates || uses.calls.iter().any(|c| mutating.contains(c))))
                && !assigned.contains(&name);
            if !ok {
                // Computed at run time: code it runs (a call) could read later globals before
                // their declarations ran (then the evaluation stops here), as could later
                // globals reading it (they are not evaluated: it is not).
                stop |= uses.impure
                    || (!uses.calls.is_empty()
                        && globals_reached(&funcs, &uses.calls)
                            .is_none_or(|g| !g.is_subset(&declared)));
                continue;
            }
            // Earlier evaluated globals are read through their fields.
            walk_expr(
                &mut Substitute {
                    a: &a,
                    names: &evaluated,
                },
                init,
            );
            let mut with_tables = decls.clone();
            if !members.is_empty() {
                with_tables
                    .statements
                    .insert(lsx_index, lsx_class(members.clone(), item.span));
            }
            let Some(lit) = evaluate(&with_tables, init) else {
                stop = true;
                continue;
            };
            members.push(field(&item.name, ty.clone(), lit, item.span));
            evaluated.insert(name);
        }
        // The functions read the evaluated globals through their fields (later values may
        // call them): in the program (its nodes have not moved) and its declarations.
        let functions = |s: &Stmt| matches!(s.kind, StmtKind::Function(_) | StmtKind::Class(_));
        let mut sub = Substitute {
            a: &a,
            names: &evaluated,
        };
        for s in program.statements.iter_mut().filter(|s| functions(s)) {
            sub.visit_stmt(s);
        }
        decls.statements = program
            .statements
            .iter()
            .filter(|s| functions(s))
            .cloned()
            .collect();
        if stop {
            break;
        }
    }
    let globals = evaluated.len();
    if globals > 0 {
        // Reads first: the analysis knows the nodes where they are (removing statements moves
        // them).
        walk_program(
            &mut Substitute {
                a: &a,
                names: &evaluated,
            },
            program,
        );
        for s in &mut program.statements {
            if let StmtKind::Global(g) = &mut s.kind {
                g.items.retain(|i| !evaluated.contains(&i.name.name));
            }
        }
        program
            .statements
            .retain(|s| !matches!(&s.kind, StmtKind::Global(g) if g.items.is_empty()));
        decls
            .statements
            .insert(lsx_index, lsx_class(members.clone(), Span::default()));
    }

    // 2. Calls of pure functions with literal arguments (not of `@inline` ones: their calls
    // are expanded, and folded where their arguments are constants).
    let inline: HashSet<String> = program
        .statements
        .iter()
        .filter_map(|s| match &s.kind {
            StmtKind::Function(f) if f.annotations.iter().any(|a| a.name.name == "inline") => {
                Some(f.name.name.clone())
            }
            _ => None,
        })
        .collect();
    let pure: HashSet<String> = pure_functions(&funcs, &HashSet::new())
        .into_iter()
        .filter(|f| !inline.contains(f))
        .collect();
    let mut calls = 0;
    if !pure.is_empty() {
        let scalars: HashMap<String, Expr> = members
            .iter()
            .filter_map(|m| match &m.kind {
                MemberKind::Field {
                    name,
                    init: Some(v),
                    ..
                } if scalar_literal(v) => Some((name.name.clone(), v.clone())),
                _ => None,
            })
            .collect();
        let mut c = Calls {
            a: &a,
            pure: &pure,
            returns: &returns,
            decls: &decls,
            evaluate: &evaluate,
            members: &mut members,
            scalars: &scalars,
            reads: HashMap::new(),
            count: 0,
        };
        walk_program(&mut c, program);
        calls = c.count;
    }
    if !members.is_empty() {
        add_members(program, members);
    }
    (globals, calls)
}

/// Globals assigned (also by a loop header) or whose content is written.
fn assigned_globals(a: &Analysis, program: &mut Program) -> HashSet<String> {
    struct Assigned<'a>(&'a Analysis, HashSet<String>);
    impl Assigned<'_> {
        fn root(mut t: &Expr) -> &Expr {
            while let ExprKind::Index { target, .. } | ExprKind::Paren(target) = &t.kind {
                t = target;
            }
            t
        }
    }
    impl VisitMut for Assigned<'_> {
        fn visit_stmt(&mut self, s: &mut Stmt) {
            // Loop headers without a declaration assign an existing variable (the analysis
            // does not bind them): by name.
            match &s.kind {
                StmtKind::For(f) if matches!(f.binding.decl, ForDecl::None) => {
                    self.1.insert(f.binding.name.name.clone());
                }
                StmtKind::ForIn(f) => {
                    for b in f.key.iter().chain([&f.value]) {
                        if matches!(b.decl, ForDecl::None) {
                            self.1.insert(b.name.name.clone());
                        }
                    }
                }
                _ => {}
            }
            walk_stmt(self, s);
        }

        fn visit_expr(&mut self, e: &mut Expr) {
            let target = match &e.kind {
                ExprKind::Binary { op, left, .. } if op.is_assignment() => Some(&**left),
                ExprKind::Unary {
                    op: UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::Ref,
                    operand,
                    ..
                }
                | ExprKind::Postfix { operand, .. } => Some(&**operand),
                ExprKind::Call { callee, args } => match &callee.kind {
                    ExprKind::Ident(f) if MUTATING.contains(&f.as_str()) => args.first(),
                    ExprKind::Member { object, name, .. }
                        if MUTATING.contains(&name.name.as_str()) =>
                    {
                        Some(&**object)
                    }
                    _ => None,
                },
                _ => None,
            };
            if let Some(t) = target {
                let t = Self::root(t);
                if let ExprKind::Ident(n) = &t.kind
                    && matches!(
                        self.0.bindings.get(&NodeId::of(t)),
                        Some(Binding::Global(_))
                    )
                {
                    self.1.insert(n.clone());
                }
            }
            walk_expr(self, e);
        }
    }
    let mut v = Assigned(a, HashSet::new());
    walk_program(&mut v, program);
    v.1
}

/// The static final field `name` of `Lsx`.
fn field(name: &Ident, ty: Option<TypeExpr>, value: Expr, span: Span) -> ClassMember {
    ClassMember {
        annotations: Vec::new(),
        access: None,
        static_span: Some(span),
        final_span: Some(span),
        kind: MemberKind::Field {
            ty,
            name: name.clone(),
            init: Some(value),
        },
        span,
    }
}

fn lsx_member(name: &str, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Member {
            object: Box::new(Expr {
                kind: ExprKind::Ident(CLASS.into()),
                span,
            }),
            name: Ident {
                name: name.to_string(),
                span,
            },
            optional: false,
        },
        span,
    }
}

fn lsx_class(members: Vec<ClassMember>, span: Span) -> Stmt {
    Stmt {
        kind: StmtKind::Class(Box::new(ClassDecl {
            annotations: Vec::new(),
            name: Ident {
                name: CLASS.into(),
                span,
            },
            type_params: Vec::new(),
            extends: None,
            members,
            enum_constants: None,
            interface: false,
            implements: Vec::new(),
        })),
        span,
    }
}

/// The members added to the class `Lsx` (made first when missing).
fn add_members(program: &mut Program, members: Vec<ClassMember>) {
    for s in &mut program.statements {
        if let StmtKind::Class(c) = &mut s.kind
            && c.name.name == CLASS
        {
            c.members.extend(members);
            return;
        }
    }
    let span = members[0].span;
    program.statements.insert(0, lsx_class(members, span));
}

/// Reads of the evaluated globals (by their binding) → `Lsx.X`.
struct Substitute<'a> {
    a: &'a Analysis,
    names: &'a HashSet<String>,
}

impl VisitMut for Substitute<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &e.kind
            && self.names.contains(n)
            && matches!(
                self.a.bindings.get(&NodeId::of(&*e)),
                Some(Binding::Global(_))
            )
        {
            *e = lsx_member(n, e.span);
            return;
        }
        walk_expr(self, e);
    }
}

struct Calls<'a, F: Fn(&Program, &Expr) -> Option<Expr>> {
    a: &'a Analysis,
    pure: &'a HashSet<String>,
    returns: &'a HashMap<String, Option<TypeExpr>>,
    decls: &'a Program,
    evaluate: &'a F,
    members: &'a mut Vec<ClassMember>,
    /// Build-time scalar globals (`Lsx.X`) and their values.
    scalars: &'a HashMap<String, Expr>,
    /// Calls whose result is only read: by how many indexes (`None`: copied whole).
    reads: HashMap<NodeId, Option<usize>>,
    count: usize,
}

/// The call under `e`'s indexes, and their number.
fn indexed(e: &Expr) -> (&Expr, usize) {
    match &e.kind {
        ExprKind::Index {
            target,
            optional: false,
            ..
        } => {
            let (c, n) = indexed(target);
            (c, n + 1)
        }
        ExprKind::Paren(x) => indexed(x),
        _ => (e, 0),
    }
}

/// Nesting depth of arrays in a literal (a scalar: 0); `None` for other containers.
fn depth(e: &Expr) -> Option<usize> {
    match &e.kind {
        ExprKind::Array(xs) => xs
            .iter()
            .map(depth)
            .try_fold(0, |m, d| d.map(|d| m.max(d)))
            .map(|d| d + 1),
        _ if scalar_literal(e) => Some(0),
        _ => None,
    }
}

impl<F: Fn(&Program, &Expr) -> Option<Expr>> Calls<'_, F> {
    /// A field name for the table `f(args)`: `band_3`, `f_m1_x` (negative numbers `m`).
    fn table_name(&self, f: &str, args: &[Expr]) -> String {
        let mut n = f.to_string();
        for a in args {
            n.push('_');
            match &a.kind {
                ExprKind::Number(x) => {
                    if x.negative {
                        n.push('m');
                    }
                    n.push_str(&x.raw.replace(['-', '.'], "_"));
                }
                ExprKind::Bool(b) => n.push_str(if *b { "t" } else { "f" }),
                _ => n.push('x'),
            }
        }
        let n: String = n
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let taken = |c: &str| {
            self.members
                .iter()
                .any(|m| matches!(&m.kind, MemberKind::Field { name, .. } if name.name == c))
        };
        (1..)
            .map(|k| {
                if k == 1 {
                    n.clone()
                } else {
                    format!("{n}_{k}")
                }
            })
            .find(|c| !taken(c))
            .expect("a free name")
    }
}

impl<F: Fn(&Program, &Expr) -> Option<Expr>> VisitMut for Calls<'_, F> {
    fn visit_expr(&mut self, e: &mut Expr) {
        // Where a result is only read.
        match &e.kind {
            ExprKind::Index { .. } => {
                let (c, n) = indexed(e);
                if matches!(c.kind, ExprKind::Call { .. }) {
                    let id = NodeId::of(c);
                    self.reads.entry(id).or_insert(Some(n));
                }
            }
            ExprKind::Call { callee, args }
                if args.len() == 1
                    && matches!(&callee.kind, ExprKind::Ident(f) if f == "clone")
                    && matches!(
                        self.a.bindings.get(&NodeId::of(&**callee)),
                        Some(Binding::System(_))
                    ) =>
            {
                let (c, _) = indexed(&args[0]);
                if matches!(c.kind, ExprKind::Call { .. }) {
                    self.reads.insert(NodeId::of(c), None);
                }
            }
            _ => {}
        }
        let id = NodeId::of(&*e);
        walk_expr(self, e);
        let ExprKind::Call { callee, args } = &mut e.kind else {
            return;
        };
        let ExprKind::Ident(f) = &callee.kind else {
            return;
        };
        if !self.pure.contains(f)
            || !matches!(
                self.a.bindings.get(&NodeId::of(&**callee)),
                Some(Binding::Function(_))
            )
        {
            return;
        }
        // Build-time scalar globals stand for their values.
        for x in args.iter_mut() {
            if let ExprKind::Member { object, name, .. } = &x.kind
                && matches!(&object.kind, ExprKind::Ident(c) if c == CLASS)
                && let Some(v) = self.scalars.get(&name.name)
            {
                *x = Expr {
                    kind: v.kind.clone(),
                    span: x.span,
                };
            }
        }
        if !args.iter().all(scalar_literal) {
            return;
        }
        let f = f.clone();
        let args = args.clone();
        let ty = self.returns.get(&f).cloned().flatten();
        let Some(v) = (self.evaluate)(self.decls, e) else {
            return;
        };
        let name = if scalar_literal(&v) {
            let name = format!("__lsxC{}", self.members.len());
            self.members.push(field(
                &Ident {
                    name: name.clone(),
                    span: e.span,
                },
                ty,
                v,
                e.span,
            ));
            name
        } else {
            // A table: only where nothing can change it.
            let read = match self.reads.get(&id) {
                Some(None) => true,
                Some(Some(n)) => depth(&v).is_some_and(|d| d <= *n),
                None => false,
            };
            if !read {
                return;
            }
            // (by text: the literals' spans differ)
            let text =
                |e: &Expr| crate::print::print_expr(e, &crate::print::PrintOptions::default()).ok();
            let key = text(&v);
            let same = self.members.iter().find_map(|m| match &m.kind {
                MemberKind::Field {
                    name,
                    init: Some(x),
                    ..
                } if key.is_some() && text(x) == key => Some(name.name.clone()),
                _ => None,
            });
            match same {
                Some(n) => n,
                None => {
                    let name = self.table_name(&f, &args);
                    self.members.push(field(
                        &Ident {
                            name: name.clone(),
                            span: e.span,
                        },
                        ty,
                        v,
                        e.span,
                    ));
                    name
                }
            }
        };
        *e = lsx_member(&name, e.span);
        self.count += 1;
    }
}

/// Spreads the build-time fields over classes `Lsx`, `Lsx2`, … when they would make too big a
/// Java method: each class initialises its static fields in its own method. Fields go in
/// order into the first class with room (half the limit each); reads follow them.
pub fn split(program: &mut Program) {
    let Some(k) = program
        .statements
        .iter()
        .position(|s| matches!(&s.kind, StmtKind::Class(c) if c.name.name == CLASS))
    else {
        return;
    };
    let size = |m: &ClassMember| -> u32 {
        let mut p = Program {
            statements: vec![lsx_class(vec![m.clone()], m.span)],
            ..program.clone()
        };
        crate::size::estimate(&mut p)
            .iter()
            .filter(|x| x.name.ends_with(".<fields>"))
            .map(|x| x.bytes)
            .sum()
    };
    let StmtKind::Class(c) = &program.statements[k].kind else {
        unreachable!()
    };
    let sizes: Vec<u32> = c.members.iter().map(size).collect();
    if sizes.iter().sum::<u32>() < crate::size::WARN {
        return;
    }
    let budget = crate::size::LIMIT / 2;
    let mut names = crate::query::Names::default();
    walk_program(&mut names, program);
    let mut bins: Vec<(Vec<ClassMember>, u32)> = Vec::new();
    let mut home: HashMap<String, usize> = HashMap::new();
    let StmtKind::Class(c) = &mut program.statements[k].kind else {
        unreachable!()
    };
    for (m, n) in std::mem::take(&mut c.members).into_iter().zip(sizes) {
        let b = match bins.iter().position(|(_, used)| used + n <= budget) {
            Some(b) => b,
            None => {
                bins.push((Vec::new(), 0));
                bins.len() - 1
            }
        };
        if let MemberKind::Field { name, .. } = &m.kind {
            home.insert(name.name.clone(), b);
        }
        bins[b].0.push(m);
        bins[b].1 += n;
    }
    // Class names: `Lsx`, then the first free `Lsx2`, `Lsx3`, …
    let mut class_names = vec![CLASS.to_string()];
    let mut next = 2;
    while class_names.len() < bins.len() {
        let n = format!("{CLASS}{next}");
        next += 1;
        if !names.0.contains_key(&n) {
            class_names.push(n);
        }
    }
    let span = program.statements[k].span;
    let classes: Vec<Stmt> = bins
        .into_iter()
        .zip(&class_names)
        .map(|((members, _), name)| {
            let mut s = lsx_class(members, span);
            if let StmtKind::Class(c) = &mut s.kind {
                c.name.name = name.clone();
            }
            s
        })
        .collect();
    program.statements.splice(k..=k, classes);
    struct Reads<'a>(&'a HashMap<String, usize>, &'a [String]);
    impl VisitMut for Reads<'_> {
        fn visit_expr(&mut self, e: &mut Expr) {
            if let ExprKind::Member { object, name, .. } = &mut e.kind
                && matches!(&object.kind, ExprKind::Ident(c) if c == CLASS)
                && let Some(&b) = self.0.get(&name.name)
            {
                object.kind = ExprKind::Ident(self.1[b].clone());
                return;
            }
            walk_expr(self, e);
        }
    }
    walk_program(&mut Reads(&home, &class_names), program);
}
