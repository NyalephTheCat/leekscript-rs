//! Block `@inline` functions: statement bodies expanded where they are called.
//!
//! ```text
//! @inline function grow(layer) {
//!     for (var i in unroll(0, 12)) layer[i] |= step(layer, i) & FREE[i]
//! }
//! grow(REACHED)       // the loop, with REACHED for layer, in a scope block
//! ```
//!
//! An `@inline` function whose body is not a single `return expression` (those are
//! [`crate::inline`]'s) is a block function: each call becomes its body in a scope block. Its
//! parameters name the arguments:
//! - a parameter the body assigns (`p = …`, `p op= …`, `p++`) is the argument itself, which
//!   must then be a variable, an element or a field: the caller's variable is updated;
//! - a parameter given a variable, a literal, `this`, or `a[k]` with a literal `k` is that
//!   argument (elements of the caller's arrays are written in place);
//! - any other argument is evaluated once, in order, into a local before the body.
//!
//! The body may end with `return e` (its only `return`): the call then also stands as
//! `return f(…)`, `x = f(…)` (a scope block ending with `return e` / `x = e`) or `var x = f(…)`
//! (in a statement list: the body joins the list, then `var x = e`); called as a statement,
//! `e` is evaluated only when it may have effects.
//!
//! Called inside an expression (`if (near(u, v))`, `a + f(b)`, `x && f(y)`, `while (f(x))`),
//! the calls run first, in the order the expression evaluates them, into locals the expression
//! then reads: the operands before a call are kept in locals when the call could change them,
//! the right side of `&&` / `||` / `??` and the branches of `?:` run only when evaluated
//! (`var t = a; if (!t) { … t = b }`), a `while` condition is re-evaluated at the top of
//! `while (true) { …; if (!c) break; … }`, and `return a || b` of booleans is `if (a) return
//! true; …; return b`. Not in `do … while` or `for` conditions. In an assignment
//! `place op= e` only when the place is a variable or `a[k]` (`k` a variable or a literal) and
//! `e` is calm: its calls are of `@inline` functions that assign only variables they declare
//! (so running them before the place is read changes nothing).
//!
//! A lambda argument (`(u, v) -> e`) is its expression where the parameter is called; one
//! whose expression calls block functions (expanded at each call, it would multiply the
//! code) and reads none of the caller's variables (those of the bodies expanded into it
//! included) becomes a function (`Square_land_near`, one per lambda text). A lambda with a
//! statement body (`(i) -> { … }`, no `return`) called as a statement is its statements, its
//! parameters renamed with the body's variables.
//!
//! Parameters have no defaults; their types (and the result's) serve the passes before this
//! one (a `Hop hop` parameter's `hop.near(…)` resolves to `Hop`'s method) and go with the
//! expansion. The body has no other `return`, and no `break` or `continue` outside its own
//! loops. The body's variables are renamed where the caller uses
//! their names; a name the body reads that the caller declares as a local is an error (it would
//! be captured). Block functions may call each other ([`MAX_DEPTH`] levels).
//!
//! The pass runs before unrolling, so `unroll` loops in a body see the arguments.

use std::collections::{HashMap, HashSet};

use leekscript_syntax::ast::*;
use leekscript_syntax::{Program, Span};

use crate::compile::Error;
use crate::query::{Names, declared, has_effects, is_loop, root, written};
use crate::visit::*;

/// Nesting limit of expansions (recursion guard).
pub const MAX_DEPTH: usize = 8;

struct BlockFn {
    params: Vec<String>,
    /// Per parameter: whether the body assigns it.
    assigned: Vec<bool>,
    body: Vec<Stmt>,
    /// Whether the body ends with `return e` (kept as its last statement).
    result: bool,
    /// Whether that `e` is a boolean (a comparison, `!`, `&&`, `||`, `true`, `false`).
    boolean: bool,
    /// Variables the body declares (renamed where taken).
    locals: Vec<String>,
    /// Names the body reads that are neither parameters nor its own variables.
    free: HashSet<String>,
}

/// Whether `f` is a block `@inline` function (its body is not one `return expression`).
pub fn is_block(f: &FunctionDecl) -> bool {
    f.annotations.iter().any(|a| a.name.name == "inline")
        && !matches!(
            f.body.statements.as_slice(),
            [Stmt {
                kind: StmtKind::Return(ReturnStmt {
                    optional: false,
                    value: Some(_),
                }),
                ..
            }]
        )
}

/// Runs the pass on `program`.
pub fn run(program: &mut Program) -> Vec<Error> {
    let mut errors = Vec::new();
    let mut fns: HashMap<String, BlockFn> = HashMap::new();
    for s in &program.statements {
        let StmtKind::Function(f) = &s.kind else {
            continue;
        };
        if !is_block(f) {
            continue;
        }
        let name = &f.name.name;
        if f.params
            .iter()
            .any(|p| p.default.is_some() || p.reference.is_some())
        {
            errors.push(Error::new(
                format!("@inline {name}: parameters without defaults or `@`"),
                f.name.span,
            ));
            continue;
        }
        let mut check = Check::default();
        let mut body = f.body.clone();
        // A final `return e`: the result (checked apart from the other statements).
        let result = body.statements.pop_if(|s| {
            matches!(
                s.kind,
                StmtKind::Return(ReturnStmt {
                    optional: false,
                    value: Some(_),
                })
            )
        });
        walk_block(&mut check, &mut body);
        if let Some(r) = &result {
            let mut r = r.clone();
            walk_stmt(&mut check, &mut r);
            check.bad = check.bad.filter(|(_, sp)| *sp != r.span);
            body.statements.push(r);
        }
        if let Some((what, span)) = check.bad {
            errors.push(Error::new(format!("@inline {name}: {what}"), span));
            continue;
        }
        let params: Vec<String> = f.params.iter().map(|p| p.name.name.clone()).collect();
        if let Some(p) = params.iter().find(|p| check.locals.contains(*p)) {
            errors.push(Error::new(
                format!("@inline {name}: the body declares the parameter `{p}` again"),
                f.name.span,
            ));
            continue;
        }
        let mut reads = Names::default();
        walk_block(&mut reads, &mut body);
        let free = reads
            .0
            .into_keys()
            .filter(|n| !params.contains(n) && !check.locals.contains(n))
            .collect();
        fns.insert(
            name.clone(),
            BlockFn {
                assigned: params.iter().map(|p| check.assigned.contains(p)).collect(),
                params,
                boolean: matches!(&result, Some(Stmt { kind: StmtKind::Return(ReturnStmt { value: Some(e), .. }), .. }) if boolean(e, &HashSet::new())),
                result: result.is_some(),
                body: body.statements,
                locals: check.locals.into_iter().collect(),
                free,
            },
        );
    }
    if fns.is_empty() || !errors.is_empty() {
        return errors;
    }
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
            _ => {}
        }
    }
    // The main block: its own variables (not the functions').
    let mut main = Caller::default();
    for s in &mut program.statements {
        if !matches!(s.kind, StmtKind::Function(_) | StmtKind::Class(_)) {
            main.scan_stmt(s);
        }
    }
    let functions: HashSet<String> = program
        .statements
        .iter()
        .filter_map(|s| match &s.kind {
            StmtKind::Function(f) => Some(f.name.name.clone()),
            _ => None,
        })
        .collect();
    let calm = calm_functions(program);
    let mut x = Expand {
        fns: &fns,
        calm: &calm,
        top: &top,
        functions: &functions,
        caller: main,
        depth: 0,
        errors: Vec::new(),
        lifted: Vec::new(),
        lifted_names: HashMap::new(),
        booleans: HashSet::new(),
    };
    let list = std::mem::take(&mut program.statements);
    let mut out = Vec::with_capacity(list.len());
    for mut s in list {
        if matches!(s.kind, StmtKind::Function(_) | StmtKind::Class(_)) {
            x.top_stmt(&mut s);
            out.push(s);
        } else {
            out.extend(x.in_list(s));
        }
    }
    out.append(&mut x.lifted);
    program.statements = out;
    errors.extend(x.errors);
    // Any other use of a block function is an error; the declarations go.
    let mut refs = Refs {
        fns: &fns,
        errors: &mut errors,
    };
    for s in &mut program.statements {
        if !matches!(&s.kind, StmtKind::Function(f) if fns.contains_key(&f.name.name)) {
            refs.visit_stmt(s);
        }
    }
    program
        .statements
        .retain(|s| !matches!(&s.kind, StmtKind::Function(f) if fns.contains_key(&f.name.name)));
    errors
}

/// The `@inline` functions that change nothing but their own variables: they assign only
/// variables they declare (not elements or fields), and call only such functions.
fn calm_functions(program: &Program) -> HashSet<String> {
    let inline: Vec<&FunctionDecl> = program
        .statements
        .iter()
        .filter_map(|s| match &s.kind {
            StmtKind::Function(f) if f.annotations.iter().any(|a| a.name.name == "inline") => {
                Some(&**f)
            }
            _ => None,
        })
        .collect();
    let mut calm: HashSet<String> = inline.iter().map(|f| f.name.name.clone()).collect();
    loop {
        let before = calm.len();
        for f in &inline {
            let mut locals = HashSet::new();
            let mut body = f.body.clone();
            walk_block(&mut Decls(&mut locals), &mut body);
            for p in &f.params {
                locals.remove(&p.name.name);
            }
            if !calm_block(&f.body, &locals, &calm) {
                calm.remove(&f.name.name);
            }
        }
        if calm.len() == before {
            return calm;
        }
    }
}

/// Whether `e` changes nothing but the variables `locals`, calling only `calm` functions.
fn calm_expr(e: &Expr, locals: &HashSet<String>, calm: &HashSet<String>) -> bool {
    !crate::query::any_expr(e, |x| {
        if let Some(w) = written(x) {
            return !matches!(root(w), Some((n, true)) if locals.contains(n));
        }
        match &x.kind {
            ExprKind::Call { callee, .. } => {
                !matches!(&callee.kind, ExprKind::Ident(n) if calm.contains(n))
            }
            ExprKind::Unary {
                op: UnaryOp::New, ..
            }
            | ExprKind::Lambda(_)
            | ExprKind::Function(_) => true,
            _ => false,
        }
    })
}

fn calm_block(b: &Block, locals: &HashSet<String>, calm: &HashSet<String>) -> bool {
    struct V<'a> {
        locals: &'a HashSet<String>,
        calm: &'a HashSet<String>,
        ok: bool,
    }
    impl VisitMut for V<'_> {
        fn visit_stmt(&mut self, s: &mut Stmt) {
            if matches!(s.kind, StmtKind::Function(_) | StmtKind::Class(_)) {
                self.ok = false;
                return;
            }
            walk_stmt(self, s);
        }
        fn visit_expr(&mut self, e: &mut Expr) {
            // (the whole expression at once: `calm_expr` looks inside it)
            self.ok &= calm_expr(e, self.locals, self.calm);
        }
    }
    let mut v = V {
        locals,
        calm,
        ok: true,
    };
    walk_block(&mut v, &mut b.clone());
    v.ok
}

/// Validity of a body, its variables and the parameters it assigns.
#[derive(Default)]
struct Check {
    bad: Option<(&'static str, Span)>,
    locals: HashSet<String>,
    assigned: HashSet<String>,
    /// Loop nesting (a `break` inside a loop of the body is the loop's).
    loops: usize,
    /// Inside a lambda (its returns are its own).
    lambda: usize,
}

impl Check {
    fn fail(&mut self, what: &'static str, span: Span) {
        if self.bad.is_none() {
            self.bad = Some((what, span));
        }
    }
}

/// A variable, or `a[k]` with `a` a variable and `k` a variable or a literal.
fn stable_place(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Ident(_) => true,
        ExprKind::Paren(x) => stable_place(x),
        ExprKind::Index { target, index, .. } => {
            matches!(target.kind, ExprKind::Ident(_))
                && matches!(index.kind, ExprKind::Ident(_) | ExprKind::Number(_))
        }
        _ => false,
    }
}

/// The variable an assignment target writes, if it is a plain name.
fn target_name(e: &Expr) -> Option<&str> {
    root(e).filter(|(_, whole)| *whole).map(|(n, _)| n)
}

impl VisitMut for Check {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &s.kind {
            StmtKind::Return(_) if self.lambda == 0 => {
                self.fail("a block @inline function returns nothing", s.span);
            }
            StmtKind::Break | StmtKind::Continue if self.loops == 0 && self.lambda == 0 => {
                self.fail("`break` / `continue` outside the body's loops", s.span);
            }
            StmtKind::Function(_) | StmtKind::Class(_) | StmtKind::Global(_) => {
                self.fail("declarations other than variables in the body", s.span);
            }
            _ => {}
        }
        self.locals
            .extend(declared(s).into_iter().map(str::to_string));
        // (a `break` in a `switch` is the switch's)
        let lp = is_loop(s) || matches!(s.kind, StmtKind::Switch(_));
        self.loops += usize::from(lp);
        walk_stmt(self, s);
        self.loops -= usize::from(lp);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        // (a lambda's parameters are the body's variables, renamed with them)
        if let ExprKind::Lambda(l) = &e.kind {
            self.locals
                .extend(l.params.iter().map(|p| p.name.name.clone()));
        }
        if let ExprKind::Function(f) = &e.kind {
            self.locals
                .extend(f.params.iter().map(|p| p.name.name.clone()));
        }
        match &e.kind {
            ExprKind::Lambda(_) | ExprKind::Function(_) => {
                self.lambda += 1;
                walk_expr(self, e);
                self.lambda -= 1;
                return;
            }
            _ => {}
        }
        if let Some(n) = written(e).and_then(target_name) {
            self.assigned.insert(n.to_string());
        }
        walk_expr(self, e);
    }
}

/// What the caller (a function, or the main block) uses: every name, and its own variables.
#[derive(Default, Clone)]
struct Caller {
    names: HashMap<String, usize>,
    locals: HashSet<String>,
}

impl Caller {
    fn scan_stmt(&mut self, s: &mut Stmt) {
        let mut n = Names::default();
        n.visit_stmt(s);
        for (k, v) in n.0 {
            *self.names.entry(k).or_default() += v;
        }
        let mut d = Decls(&mut self.locals);
        d.visit_stmt(s);
    }
}

/// Variables declared (and parameters, loop variables).
struct Decls<'a>(&'a mut HashSet<String>);

impl VisitMut for Decls<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if matches!(s.kind, StmtKind::Function(_) | StmtKind::Class(_)) {
            return;
        }
        self.0.extend(declared(s).into_iter().map(str::to_string));
        walk_stmt(self, s);
    }

    fn visit_param(&mut self, p: &mut Param) {
        self.0.insert(p.name.name.clone());
        walk_param(self, p);
    }
}

struct Expand<'a> {
    fns: &'a HashMap<String, BlockFn>,
    /// `@inline` functions that change nothing outside their own variables.
    calm: &'a HashSet<String>,
    top: &'a HashSet<String>,
    /// Top-level functions (never null).
    functions: &'a HashSet<String>,
    caller: Caller,
    depth: usize,
    errors: Vec<Error>,
    /// Functions made of lambda arguments, and their names by the lambda's text.
    lifted: Vec<Stmt>,
    lifted_names: HashMap<String, String>,
    /// Locals holding a boolean result of a lifted call.
    booleans: HashSet<String>,
}

/// Where a call stands, and so what becomes of the body's result.
#[derive(Clone)]
enum Use {
    /// `f(…);`
    Statement,
    /// `return f(…);`
    Return,
    /// `var x = f(…);` (the declaration without its value)
    Declare(VarDecl),
    /// `x = f(…);` (the target)
    Assign(Expr),
}

/// The block function a statement calls, with its arguments and the call's use.
fn block_call<'a>(
    s: &'a Stmt,
    fns: &HashMap<String, BlockFn>,
) -> Option<(&'a str, &'a [Expr], Use)> {
    let call = |e: &'a Expr| match &e.kind {
        ExprKind::Call { callee, args } => match &callee.kind {
            ExprKind::Ident(n) if fns.contains_key(n) => Some((n.as_str(), args.as_slice())),
            _ => None,
        },
        _ => None,
    };
    match &s.kind {
        StmtKind::Expr(e) => {
            if let Some((n, a)) = call(e) {
                return Some((n, a, Use::Statement));
            }
            match &e.kind {
                ExprKind::Binary {
                    op: BinaryOp::Assign,
                    left,
                    right,
                    ..
                } if matches!(left.kind, ExprKind::Ident(_)) => {
                    call(right).map(|(n, a)| (n, a, Use::Assign((**left).clone())))
                }
                _ => None,
            }
        }
        StmtKind::Return(ReturnStmt {
            optional: false,
            value: Some(v),
        }) => call(v).map(|(n, a)| (n, a, Use::Return)),
        StmtKind::Var(d) => match d.items.as_slice() {
            [item] => call(item.init.as_ref()?).map(|(n, a)| {
                let mut d = d.clone();
                d.items[0].init = None;
                (n, a, Use::Declare(d))
            }),
            _ => None,
        },
        _ => None,
    }
}

/// An argument that may stand for its parameter wherever the body uses it.
fn simple(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Ident(_)
        | ExprKind::This
        | ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::Null => true,
        ExprKind::Index {
            target,
            index,
            optional: false,
        } => {
            matches!(target.kind, ExprKind::Ident(_) | ExprKind::This)
                && matches!(index.kind, ExprKind::Number(_))
        }
        ExprKind::Paren(x) => simple(x),
        _ => false,
    }
}

fn place(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Ident(_)
        | ExprKind::Index {
            optional: false, ..
        } => true,
        ExprKind::Member {
            optional: false, ..
        } => true,
        ExprKind::Paren(x) => place(x),
        _ => false,
    }
}

impl Expand<'_> {
    fn top_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Function(f) = &mut s.kind {
            if self.fns.contains_key(&f.name.name) {
                return;
            }
            let saved = std::mem::take(&mut self.caller);
            let mut c = Caller::default();
            let mut body = Stmt {
                kind: StmtKind::Block(f.body.clone()),
                span: s.span,
            };
            c.scan_stmt(&mut body);
            for p in &f.params {
                c.locals.insert(p.name.name.clone());
                *c.names.entry(p.name.name.clone()).or_default() += 1;
            }
            self.caller = c;
            walk_stmt(self, s);
            self.caller = saved;
            return;
        }
        if let StmtKind::Class(_) = &s.kind {
            // Methods: their own callers.
            let saved = self.caller.clone();
            let mut c = Caller::default();
            c.scan_stmt(s);
            self.caller = c;
            walk_stmt(self, s);
            self.caller = saved;
            return;
        }
        self.stmt_in_list(s);
    }

    /// A statement of a list: what it becomes (a declaration by a call, two statements).
    fn in_list(&mut self, mut s: Stmt) -> Vec<Stmt> {
        if let Some(stmts) = self.lift_stmt(&s) {
            return stmts.into_iter().flat_map(|s| self.in_list(s)).collect();
        }
        if let Some((_, _, Use::Declare(d))) = block_call(&s, self.fns) {
            // The body in the list (its variables are renamed apart from the caller's), then
            // the declaration with the result.
            let Some(b) = self.call(&mut s, Some(d.clone())) else {
                return vec![s];
            };
            let StmtKind::Block(mut b) = b.kind else {
                unreachable!("an expansion is a block")
            };
            let last = b.statements.pop().expect("the result's assignment");
            let StmtKind::Expr(Expr {
                kind: ExprKind::Binary { right, .. },
                ..
            }) = last.kind
            else {
                unreachable!("the result is assigned")
            };
            let mut d = d;
            d.items[0].init = Some(*right);
            b.statements.push(Stmt {
                kind: StmtKind::Var(d),
                span: last.span,
            });
            return b.statements;
        }
        self.stmt_in_list(&mut s);
        vec![s]
    }

    fn stmt_in_list(&mut self, s: &mut Stmt) {
        if let Some(stmts) = self.lift_stmt(s) {
            // (a brace-less body: the statements in a scope block)
            let span = s.span;
            let statements = stmts.into_iter().flat_map(|s| self.in_list(s)).collect();
            *s = Stmt {
                kind: StmtKind::Block(Block { statements, span }),
                span,
            };
            return;
        }
        if let Some(b) = self.call(s, None) {
            *s = b;
            return;
        }
        walk_stmt(self, s);
    }

    /// The scope block a statement calling a block function becomes (`None`: not such a
    /// call, or an error). `declared`: a `var x = f(…)` whose declaration the list keeps.
    fn call(&mut self, s: &mut Stmt, declared: Option<VarDecl>) -> Option<Stmt> {
        let (name, args, mut use_) = block_call(s, self.fns)?;
        let (name, args) = (name.to_string(), args.to_vec());
        let f = &self.fns[&name];
        if let Use::Declare(d) = &use_ {
            if declared.is_none() {
                self.errors.push(Error::new(
                    format!("@inline {name}: a variable declared by its call must be in a statement list"),
                    s.span,
                ));
                return None;
            }
            use_ = Use::Assign(Expr {
                kind: ExprKind::Ident(d.items[0].name.name.clone()),
                span: d.items[0].name.span,
            });
        }
        if !f.result && !matches!(use_, Use::Statement) {
            self.errors.push(Error::new(
                format!("@inline {name}: the body returns nothing (no final `return`)"),
                s.span,
            ));
            return None;
        }
        let mut b = self.expand(&name, f, &args, s.span)?;
        let StmtKind::Block(block) = &mut b.kind else {
            unreachable!("an expansion is a block")
        };
        if f.result {
            let last = block.statements.pop().expect("the result");
            let StmtKind::Return(ReturnStmt { value: Some(e), .. }) = last.kind else {
                unreachable!("the result is the last statement")
            };
            let span = last.span;
            let kind = match use_ {
                Use::Statement if has_effects(&e) => Some(StmtKind::Expr(e)),
                Use::Statement => None,
                Use::Return => Some(StmtKind::Return(ReturnStmt {
                    optional: false,
                    value: Some(e),
                })),
                Use::Assign(target) => Some(StmtKind::Expr(Expr {
                    kind: ExprKind::Binary {
                        op: BinaryOp::Assign,
                        op_span: span,
                        left: Box::new(target),
                        right: Box::new(e),
                    },
                    span,
                })),
                Use::Declare(_) => unreachable!("made an assignment above"),
            };
            if let Some(kind) = kind {
                block.statements.push(Stmt { kind, span });
            }
        }
        Some(b)
    }

    /// The scope block a call becomes.
    fn expand(&mut self, name: &str, f: &BlockFn, args: &[Expr], span: Span) -> Option<Stmt> {
        if args.len() != f.params.len() {
            self.errors.push(Error::new(
                format!("@inline {name}: {} arguments expected", f.params.len()),
                span,
            ));
            return None;
        }
        if self.depth >= MAX_DEPTH {
            self.errors.push(Error::new(
                format!("@inline {name}: expansions nested deeper than {MAX_DEPTH}"),
                span,
            ));
            return None;
        }
        if let Some(n) = f.free.iter().find(|n| self.caller.locals.contains(*n)) {
            self.errors.push(Error::new(
                format!(
                    "@inline {name}: the caller's variable `{n}` would hide the name the body reads"
                ),
                span,
            ));
            return None;
        }
        // The body's variables, renamed where the caller (or an argument) uses their names.
        let mut arg_names = Names::default();
        for a in args {
            arg_names.visit_expr(&mut a.clone());
        }
        let mut renames: HashMap<String, String> = HashMap::new();
        let taken = |n: &str, c: &Caller| {
            c.names.contains_key(n) || self.top.contains(n) || arg_names.0.contains_key(n)
        };
        for l in &f.locals {
            if taken(l, &self.caller) {
                let fresh = (2..)
                    .map(|k| format!("{l}{k}"))
                    .find(|c| !taken(c, &self.caller) && !f.locals.contains(c))
                    .expect("a free name");
                self.caller.names.insert(fresh.clone(), 1);
                self.caller.locals.insert(fresh.clone());
                renames.insert(l.clone(), fresh);
            } else {
                self.caller.names.insert(l.clone(), 1);
                self.caller.locals.insert(l.clone());
            }
        }
        let mut stmts = Vec::new();
        let mut subst: HashMap<String, Expr> = HashMap::new();
        for ((p, a), assigned) in f.params.iter().zip(args).zip(&f.assigned) {
            if *assigned {
                if !place(a) {
                    self.errors.push(Error::new(
                        format!("@inline {name}: `{p}` is assigned: its argument must be a variable, an element or a field"),
                        a.span,
                    ));
                    return None;
                }
                subst.insert(p.clone(), a.clone());
            } else if let Some(f) = self.lift_lambda(name, p, a) {
                subst.insert(
                    p.clone(),
                    Expr {
                        kind: ExprKind::Ident(f),
                        span: a.span,
                    },
                );
            } else if simple(a) || matches!(a.kind, ExprKind::Lambda(_)) {
                // (a lambda: its body where it is called)
                subst.insert(p.clone(), a.clone());
            } else {
                let fresh = (1..)
                    .map(|k| if k == 1 { p.clone() } else { format!("{p}{k}") })
                    .find(|c| !taken(c, &self.caller) && !f.locals.contains(c))
                    .expect("a free name");
                self.caller.names.insert(fresh.clone(), 1);
                self.caller.locals.insert(fresh.clone());
                stmts.push(Stmt {
                    kind: StmtKind::Var(VarDecl {
                        annotations: Vec::new(),
                        kind: DeclKind::Var(span),
                        items: vec![VarItem {
                            name: Ident {
                                name: fresh.clone(),
                                span: a.span,
                            },
                            init: Some(a.clone()),
                            span: a.span,
                        }],
                    }),
                    span: a.span,
                });
                subst.insert(
                    p.clone(),
                    Expr {
                        kind: ExprKind::Ident(fresh),
                        span: a.span,
                    },
                );
            }
        }
        let mut body = f.body.clone();
        let never_null: HashSet<String> = self
            .functions
            .iter()
            .chain(self.lifted_names.values())
            .filter(|f| !self.caller.locals.contains(*f))
            .cloned()
            .collect();
        let mut sub = Subst {
            subst: &subst,
            renames: &renames,
            never_null: &never_null,
        };
        for s in &mut body {
            sub.visit_stmt(s);
        }
        // Calls of block functions in the body.
        self.depth += 1;
        for s in body {
            stmts.extend(self.in_list(s));
        }
        self.depth -= 1;
        Some(Stmt {
            kind: StmtKind::Block(Block {
                statements: stmts,
                span,
            }),
            span,
        })
    }
}

/// Lambda arguments made functions.
impl Expand<'_> {
    /// A lambda given for parameter `p` of `f` whose body calls block functions (expanded at
    /// each call, it would multiply the code), and reads no local of the caller: the name of a
    /// function made of it (one per lambda text).
    fn lift_lambda(&mut self, f: &str, p: &str, a: &Expr) -> Option<String> {
        let (params, body) = lambda(a)?;
        if !self.calls_block(body)
            || Names::of_expr(body)
                .0
                .keys()
                .any(|n| !params.contains(&n.as_str()) && self.caller.locals.contains(n))
        {
            return None;
        }
        let key = crate::print::print_expr(a, &crate::print::PrintOptions::default()).ok()?;
        if let Some(n) = self.lifted_names.get(&key) {
            return Some(n.clone());
        }
        let base = format!("{f}_{p}");
        let used: HashSet<&String> = self.lifted_names.values().collect();
        let name = (1..)
            .map(|k| {
                if k == 1 {
                    base.clone()
                } else {
                    format!("{base}{k}")
                }
            })
            .find(|c| {
                !self.top.contains(c) && !used.contains(c) && !self.caller.names.contains_key(c)
            })
            .expect("a free name");
        let ExprKind::Lambda(l) = &a.kind else {
            unreachable!("a lambda")
        };
        let span = a.span;
        // A call of a block function without a result is a statement; anything else returned.
        let statement = matches!(&body.kind, ExprKind::Call { callee, .. }
            if matches!(&callee.kind, ExprKind::Ident(n) if self.fns.get(n).is_some_and(|b| !b.result)));
        let kind = if statement {
            StmtKind::Expr(body.clone())
        } else {
            StmtKind::Return(ReturnStmt {
                optional: false,
                value: Some(body.clone()),
            })
        };
        let mut s = Stmt {
            kind: StmtKind::Function(Box::new(FunctionDecl {
                annotations: Vec::new(),
                name: Ident {
                    name: name.clone(),
                    span,
                },
                type_params: Vec::new(),
                params: l
                    .params
                    .iter()
                    .map(|q| Param {
                        ty: q.ty.clone(),
                        reference: None,
                        name: q.name.clone(),
                        default: None,
                        span: q.name.span,
                    })
                    .collect(),
                ret: None,
                body: Block {
                    statements: vec![Stmt { kind, span }],
                    span,
                },
            })),
            span,
        };
        self.lifted_names.insert(key, name.clone());
        self.top_stmt(&mut s);
        self.lifted.push(s);
        Some(name)
    }
}

/// Calls inside expressions.
impl Expand<'_> {
    /// Whether `e` calls a block function (lambdas aside: not evaluated there).
    fn calls_block(&self, e: &Expr) -> bool {
        struct Find<'a>(&'a HashMap<String, BlockFn>, bool);
        impl VisitMut for Find<'_> {
            fn visit_expr(&mut self, e: &mut Expr) {
                match &e.kind {
                    ExprKind::Lambda(_) | ExprKind::Function(_) => return,
                    ExprKind::Call { callee, .. } if matches!(&callee.kind, ExprKind::Ident(n) if self.0.contains_key(n)) =>
                    {
                        self.1 = true;
                    }
                    _ => {}
                }
                walk_expr(self, e);
            }
        }
        let mut f = Find(self.fns, false);
        f.visit_expr(&mut e.clone());
        f.1
    }

    /// A local for the result of a call of `base` (tidied to `base` where that name is free).
    fn temporary(&mut self, base: &str) -> String {
        let n = (1..)
            .map(|k| format!("__lsxB{k}_{base}"))
            .find(|c| !self.caller.names.contains_key(c) && !self.top.contains(c))
            .expect("a free name");
        self.caller.names.insert(n.clone(), 1);
        n
    }

    /// A statement where block functions are called inside expressions, as statements calling
    /// them first (`var t = f(…)`), in the order the expressions evaluate them (`None`: no such
    /// call, or an error).
    fn lift_stmt(&mut self, s: &Stmt) -> Option<Vec<Stmt>> {
        if block_call(s, self.fns).is_some() {
            return None;
        }
        let span = s.span;
        let stmt = |kind| Stmt { kind, span };
        let mut pre = Vec::new();
        match &s.kind {
            // `place op= e`, the place a variable or `a[k]` (k a variable or a literal), e
            // changing nothing but its own variables: its calls run before the place is read.
            StmtKind::Expr(Expr {
                kind:
                    ExprKind::Binary {
                        op,
                        left,
                        right,
                        ..
                    },
                ..
            }) if op.is_assignment()
                && self.calls_block(right)
                && stable_place(left)
                && calm_expr(right, &HashSet::new(), self.calm) =>
            {
                let r = self.lift(right, false, &mut pre)?;
                let mut e = s.clone();
                if let StmtKind::Expr(Expr {
                    kind: ExprKind::Binary { right, .. },
                    ..
                }) = &mut e.kind
                {
                    **right = r;
                }
                pre.push(e);
            }
            StmtKind::Expr(e) if self.calls_block(e) => {
                let e = self.lift(e, false, &mut pre)?;
                // (a bare result is not needed)
                if !matches!(e.kind, ExprKind::Ident(_)) {
                    pre.push(stmt(StmtKind::Expr(e)));
                }
            }
            StmtKind::Return(ReturnStmt {
                optional: false,
                value: Some(e),
            }) if self.calls_block(e) => {
                if let Some(stmts) = self.lift_return(e) {
                    return Some(stmts);
                }
                let e = self.lift(e, false, &mut pre)?;
                pre.push(stmt(StmtKind::Return(ReturnStmt {
                    optional: false,
                    value: Some(e),
                })));
            }
            StmtKind::Var(d)
                if d.items
                    .iter()
                    .any(|i| i.init.as_ref().is_some_and(|e| self.calls_block(e))) =>
            {
                // One declaration per item, each item's value lifted.
                for item in &d.items {
                    let mut item = item.clone();
                    if let Some(e) = &item.init {
                        item.init = Some(self.lift(e, false, &mut pre)?);
                    }
                    pre.push(stmt(StmtKind::Var(VarDecl {
                        items: vec![item],
                        ..d.clone()
                    })));
                }
            }
            StmtKind::If(i) if self.chain_calls_block(i) => {
                let mut i = i.clone();
                i.cond = self.lift(&i.cond, true, &mut pre)?;
                // An `else if` evaluating a call: its own statement in an `else`.
                if let Some(b) = &mut i.else_branch
                    && let ElseKind::If(next) = &b.kind
                    && self.chain_calls_block(next)
                {
                    let inner = Stmt {
                        kind: StmtKind::If(next.clone()),
                        span: b.span,
                    };
                    b.kind = ElseKind::Else(Body::Block(Block {
                        statements: vec![inner],
                        span: b.span,
                    }));
                }
                pre.push(stmt(StmtKind::If(i)));
            }
            StmtKind::While(w) if self.calls_block(&w.cond) => {
                // while (true) { the calls; if (!c) break; the body }
                let c = self.lift(&w.cond, true, &mut pre)?;
                pre.push(stmt(StmtKind::If(IfStmt {
                    cond: not_test(c),
                    then_body: Body::Single(Box::new(stmt(StmtKind::Break))),
                    else_branch: None,
                })));
                match &w.body {
                    Body::Block(b) => pre.extend(b.statements.iter().cloned()),
                    Body::Single(x) => pre.push((**x).clone()),
                    Body::Empty(_) => {}
                }
                return Some(vec![stmt(StmtKind::While(WhileStmt {
                    cond: Expr {
                        kind: ExprKind::Bool(true),
                        span: w.cond.span,
                    },
                    body: Body::Block(Block {
                        statements: pre,
                        span,
                    }),
                }))]);
            }
            StmtKind::DoWhile(d) if self.calls_block(&d.cond) => {
                self.errors.push(Error::new(
                    "a block function in a `do … while` condition (write it as `while`)",
                    d.cond.span,
                ));
                return None;
            }
            StmtKind::For(f) if self.calls_block(&f.cond) || self.calls_block(&f.incr) => {
                self.errors.push(Error::new(
                    "a block function in a `for` condition or update (write it as `while`)",
                    s.span,
                ));
                return None;
            }
            _ => return None,
        }
        Some(pre)
    }

    /// `return a || b` / `return a && b` of booleans, `b` calling a block function: `if (a)
    /// return true;` (`if (!a) return false;`), then `return b` (no local for the result).
    fn lift_return(&mut self, e: &Expr) -> Option<Vec<Stmt>> {
        let mut e = e;
        while let ExprKind::Paren(x) = &e.kind {
            e = x;
        }
        let ExprKind::Binary {
            op: op @ (BinaryOp::And | BinaryOp::Or),
            left,
            right,
            ..
        } = &e.kind
        else {
            return None;
        };
        if !self.calls_block(right) {
            return None;
        }
        let (saved, names) = (self.errors.len(), self.caller.names.clone());
        let mut pre = Vec::new();
        let l = self.lift(left, false, &mut pre);
        let mut rest = Vec::new();
        let r = self.lift(right, false, &mut rest);
        let (Some(l), Some(r)) = (l, r) else {
            self.errors.truncate(saved);
            self.caller.names = names;
            return None;
        };
        if !boolean(&l, &self.booleans) || !boolean(&r, &self.booleans) {
            // (lifted again by the general case)
            self.errors.truncate(saved);
            self.caller.names = names;
            return None;
        }
        let span = e.span;
        let ret = |value: Expr| Stmt {
            kind: StmtKind::Return(ReturnStmt {
                optional: false,
                value: Some(value),
            }),
            span,
        };
        let or = *op == BinaryOp::Or;
        let guard = if or { l } else { not(l) };
        pre.push(if_then(
            guard,
            vec![ret(Expr {
                kind: ExprKind::Bool(or),
                span,
            })],
            None,
            span,
        ));
        pre.extend(rest);
        pre.push(ret(r));
        Some(pre)
    }

    /// Whether an `if` or one of its `else if`s calls a block function in its condition.
    fn chain_calls_block(&self, i: &IfStmt) -> bool {
        self.calls_block(&i.cond)
            || matches!(&i.else_branch, Some(b) if matches!(&b.kind, ElseKind::If(next) if self.chain_calls_block(next)))
    }

    /// `e` with its block calls made statements of `pre` (their results in locals), in order;
    /// `test`: only its truth matters (a condition).
    fn lift(&mut self, e: &Expr, test: bool, pre: &mut Vec<Stmt>) -> Option<Expr> {
        if !self.calls_block(e) {
            return Some(e.clone());
        }
        let span = e.span;
        let ident = |n: &str| Expr {
            kind: ExprKind::Ident(n.to_string()),
            span,
        };
        match &e.kind {
            ExprKind::Paren(x) => self.lift(x, test, pre),
            ExprKind::Call { callee, args } if matches!(&callee.kind, ExprKind::Ident(n) if self.fns.contains_key(n)) =>
            {
                let ExprKind::Ident(f) = &callee.kind else {
                    unreachable!("a name")
                };
                let f = f.clone();
                let args = self.lift_all(args, pre)?;
                let t = self.temporary(&f);
                if self.fns[&f].boolean {
                    self.booleans.insert(t.clone());
                }
                pre.push(declare(
                    &t,
                    Some(Expr {
                        kind: ExprKind::Call {
                            callee: callee.clone(),
                            args,
                        },
                        span,
                    }),
                    span,
                ));
                Some(ident(&t))
            }
            ExprKind::Unary {
                op: UnaryOp::Not | UnaryOp::NotKeyword,
                operand,
                ..
            } => Some(not_test(self.lift(operand, true, pre)?)),
            ExprKind::Binary {
                op: op @ (BinaryOp::And | BinaryOp::Or | BinaryOp::Coalesce),
                left,
                right,
                ..
            } if self.calls_block(right) => {
                // The right side's calls only when the left side does not decide.
                let l = self.lift(left, test || *op == BinaryOp::Coalesce, pre)?;
                let t = self.temporary("test");
                let mut then = Vec::new();
                let r = self.lift(right, test, &mut then)?;
                let (init, guard, value) = match op {
                    BinaryOp::Coalesce => (
                        Some(l),
                        Expr {
                            kind: ExprKind::Binary {
                                op: BinaryOp::Eq,
                                op_span: span,
                                left: Box::new(ident(&t)),
                                right: Box::new(Expr {
                                    kind: ExprKind::Null,
                                    span,
                                }),
                            },
                            span,
                        },
                        r,
                    ),
                    // In a condition (or of booleans) the local holds the deciding value;
                    // elsewhere a boolean.
                    _ if test || (boolean(&l, &self.booleans) && boolean(&r, &self.booleans)) => (
                        Some(l),
                        if *op == BinaryOp::And {
                            ident(&t)
                        } else {
                            not_test(ident(&t))
                        },
                        r,
                    ),
                    _ => (
                        Some(Expr {
                            kind: ExprKind::Bool(*op == BinaryOp::Or),
                            span,
                        }),
                        if *op == BinaryOp::And { l } else { not(l) },
                        not(not(r)),
                    ),
                };
                pre.push(declare(&t, init, span));
                then.push(assign(&t, value, span));
                pre.push(if_then(guard, then, None, span));
                Some(ident(&t))
            }
            ExprKind::Ternary {
                cond,
                then,
                otherwise,
            } => {
                let c = self.lift(cond, true, pre)?;
                if !self.calls_block(then) && !self.calls_block(otherwise) {
                    return Some(Expr {
                        kind: ExprKind::Ternary {
                            cond: Box::new(c),
                            then: then.clone(),
                            otherwise: otherwise.clone(),
                        },
                        span,
                    });
                }
                let t = self.temporary("choice");
                let mut a = Vec::new();
                let x = self.lift(then, test, &mut a)?;
                a.push(assign(&t, x, span));
                let mut b = Vec::new();
                let y = self.lift(otherwise, test, &mut b)?;
                b.push(assign(&t, y, span));
                pre.push(declare(&t, None, span));
                pre.push(if_then(c, a, Some(b), span));
                Some(ident(&t))
            }
            ExprKind::Lambda(_) | ExprKind::Function(_) => Some(e.clone()),
            _ if written(e).is_some() => {
                self.errors.push(Error::new(
                    "a block function called inside an assignment's expression (assign its result first)",
                    span,
                ));
                None
            }
            _ => {
                // Operands in order: those before the last call evaluated first, into locals.
                let mut e = e.clone();
                let mut operands = operands(&mut e);
                if operands.is_empty() {
                    self.errors.push(Error::new(
                        "a block function called where its expression cannot be split (assign its result first)",
                        span,
                    ));
                    return None;
                }
                let owned: Vec<Expr> = operands.iter().map(|o| (**o).clone()).collect();
                let lifted = self.lift_all(&owned, pre)?;
                for (o, l) in operands.iter_mut().zip(lifted) {
                    **o = l;
                }
                Some(e)
            }
        }
    }

    /// Operands evaluated in order: each one before the last that calls a block function kept
    /// in a local when the calls could change it (anything but a constant; a variable only when
    /// a block function assigns a parameter).
    fn lift_all(&mut self, xs: &[Expr], pre: &mut Vec<Stmt>) -> Option<Vec<Expr>> {
        let last = xs.iter().rposition(|x| self.calls_block(x));
        let assigns = self.fns.values().any(|f| f.assigned.iter().any(|a| *a));
        let mut out = Vec::new();
        for (k, x) in xs.iter().enumerate() {
            let mut v = self.lift(x, false, pre)?;
            let stays = constant(&v) || (!assigns && matches!(v.kind, ExprKind::Ident(_)));
            if last.is_some_and(|l| k < l) && !stays {
                let t = self.temporary("value");
                pre.push(declare(&t, Some(v), x.span));
                v = Expr {
                    kind: ExprKind::Ident(t),
                    span: x.span,
                };
            }
            out.push(v);
        }
        Some(out)
    }
}

/// The direct operands of `e`, in evaluation order (none for the forms not split).
fn operands(e: &mut Expr) -> Vec<&mut Expr> {
    match &mut e.kind {
        ExprKind::Binary { left, right, .. } => vec![&mut **left, &mut **right],
        ExprKind::Unary { operand, .. } | ExprKind::Postfix { operand, .. } => {
            vec![&mut **operand]
        }
        ExprKind::Call { callee, args } => {
            // (a named function is no value to keep)
            let mut v: Vec<&mut Expr> = Vec::new();
            if !matches!(callee.kind, ExprKind::Ident(_)) {
                v.push(&mut **callee);
            }
            v.extend(args.iter_mut());
            v
        }
        ExprKind::Index { target, index, .. } => vec![&mut **target, &mut **index],
        ExprKind::Member { object, .. } => vec![&mut **object],
        ExprKind::Array(items) => items.iter_mut().collect(),
        _ => Vec::new(),
    }
}

/// A value no call can change: a literal, a local the caller holds (made by the lifting), a
/// function name.
fn constant(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::Null
        | ExprKind::This => true,
        ExprKind::Ident(n) => n.starts_with("__lsxB"),
        ExprKind::Paren(x) => constant(x),
        _ => false,
    }
}

/// Whether `e` is a boolean: a comparison, `!`, `&&`, `||`, a boolean literal, a local in
/// `locals`.
fn boolean(e: &Expr, locals: &HashSet<String>) -> bool {
    match &e.kind {
        ExprKind::Bool(_) => true,
        ExprKind::Ident(n) => locals.contains(n),
        ExprKind::Paren(x) => boolean(x, locals),
        ExprKind::Unary {
            op: UnaryOp::Not | UnaryOp::NotKeyword,
            ..
        } => true,
        ExprKind::Binary { op, .. } => matches!(
            op,
            BinaryOp::Eq
                | BinaryOp::Ne
                | BinaryOp::StrictEq
                | BinaryOp::StrictNe
                | BinaryOp::Lt
                | BinaryOp::Le
                | BinaryOp::Gt
                | BinaryOp::Ge
                | BinaryOp::And
                | BinaryOp::Or
        ),
        ExprKind::Ternary {
            then, otherwise, ..
        } => boolean(then, locals) && boolean(otherwise, locals),
        _ => false,
    }
}

/// `!e` (`!(a != b)` is `a == b`: both booleans).
fn not(e: Expr) -> Expr {
    let span = e.span;
    let e = match e.kind {
        ExprKind::Paren(x) => *x,
        _ => e,
    };
    if let ExprKind::Binary {
        op: op @ (BinaryOp::Eq | BinaryOp::Ne | BinaryOp::StrictEq | BinaryOp::StrictNe),
        op_span,
        left,
        right,
    } = e.kind
    {
        let op = match op {
            BinaryOp::Eq => BinaryOp::Ne,
            BinaryOp::Ne => BinaryOp::Eq,
            BinaryOp::StrictEq => BinaryOp::StrictNe,
            _ => BinaryOp::StrictEq,
        };
        return Expr {
            kind: ExprKind::Binary {
                op,
                op_span,
                left,
                right,
            },
            span,
        };
    }
    Expr {
        kind: ExprKind::Unary {
            op: UnaryOp::Not,
            op_span: span,
            operand: Box::new(e),
        },
        span,
    }
}

/// `!e` where only its truth matters (`!!x` is `x` there).
fn not_test(e: Expr) -> Expr {
    match e.kind {
        ExprKind::Unary {
            op: UnaryOp::Not | UnaryOp::NotKeyword,
            operand,
            ..
        } => *operand,
        ExprKind::Paren(x) => not_test(*x),
        _ => not(e),
    }
}

fn declare(name: &str, init: Option<Expr>, span: Span) -> Stmt {
    Stmt {
        kind: StmtKind::Var(VarDecl {
            annotations: Vec::new(),
            kind: DeclKind::Var(span),
            items: vec![VarItem {
                name: Ident {
                    name: name.to_string(),
                    span,
                },
                init,
                span,
            }],
        }),
        span,
    }
}

fn assign(name: &str, value: Expr, span: Span) -> Stmt {
    Stmt {
        kind: StmtKind::Expr(Expr {
            kind: ExprKind::Binary {
                op: BinaryOp::Assign,
                op_span: span,
                left: Box::new(Expr {
                    kind: ExprKind::Ident(name.to_string()),
                    span,
                }),
                right: Box::new(value),
            },
            span,
        }),
        span,
    }
}

fn if_then(cond: Expr, then: Vec<Stmt>, otherwise: Option<Vec<Stmt>>, span: Span) -> Stmt {
    let block = |statements| Body::Block(Block { statements, span });
    Stmt {
        kind: StmtKind::If(IfStmt {
            cond,
            then_body: block(then),
            else_branch: otherwise.map(|o| {
                Box::new(ElseBranch {
                    span,
                    kind: ElseKind::Else(block(o)),
                })
            }),
        }),
        span,
    }
}

impl VisitMut for Expand<'_> {
    fn visit_block(&mut self, b: &mut Block) {
        let list = std::mem::take(&mut b.statements);
        for s in list {
            b.statements.extend(self.in_list(s));
        }
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        self.stmt_in_list(s);
    }
}

/// Parameters → arguments, body variables → their new names.
struct Subst<'a> {
    subst: &'a HashMap<String, Expr>,
    renames: &'a HashMap<String, String>,
    /// Function names and lambdas given as arguments compare unequal to `null`: `then != null`
    /// with a function for `then` is `true` (with `null`, the folding passes take it).
    never_null: &'a HashSet<String>,
}

impl Subst<'_> {
    fn ident(&self, i: &mut Ident) {
        if let Some(n) = self.renames.get(&i.name) {
            i.name = n.clone();
        }
    }
}

/// The expression a lambda returns, and its parameters' names (`(u, v) -> e`, or a body that
/// is one `return e`).
fn lambda(e: &Expr) -> Option<(Vec<&str>, &Expr)> {
    let ExprKind::Lambda(l) = &e.kind else {
        return None;
    };
    let body = match &l.body {
        LambdaBody::Expr(x) => &**x,
        LambdaBody::Block(b) => match b.statements.as_slice() {
            [
                Stmt {
                    kind:
                        StmtKind::Return(ReturnStmt {
                            optional: false,
                            value: Some(x),
                        }),
                    ..
                },
            ] => x,
            _ => return None,
        },
    };
    Some((
        l.params.iter().map(|p| p.name.name.as_str()).collect(),
        body,
    ))
}

/// `l(args)` for a lambda `l`: its expression, the arguments for its parameters (`None` when
/// an argument that is not simple would be evaluated other than once).
fn reduce(l: &Expr, args: &[Expr]) -> Option<Expr> {
    let (params, body) = lambda(l)?;
    if params.len() != args.len() {
        return None;
    }
    let names = Names::of_expr(body);
    if params
        .iter()
        .zip(args)
        .any(|(p, a)| !simple(a) && names.count(p) != 1)
    {
        return None;
    }
    let subst: HashMap<String, Expr> = params
        .iter()
        .map(|p| p.to_string())
        .zip(args.iter().cloned())
        .collect();
    let mut body = body.clone();
    Subst {
        subst: &subst,
        renames: &HashMap::new(),
        never_null: &HashSet::new(),
    }
    .visit_expr(&mut body);
    // (the tree keeps the grouping: the printer adds the parentheses it needs)
    Some(body)
}

/// `l(args);` for a lambda `l` with a statement body (no `return`): its statements, the
/// arguments for its parameters (`None` when an argument that is not simple would be
/// evaluated other than once).
fn reduce_statement(l: &Expr, args: &[Expr]) -> Option<Stmt> {
    let ExprKind::Lambda(l) = &l.kind else {
        return None;
    };
    let LambdaBody::Block(b) = &l.body else {
        return None;
    };
    let mut returns = false;
    let mut body = b.clone();
    struct R<'a>(&'a mut bool);
    impl VisitMut for R<'_> {
        fn visit_stmt(&mut self, s: &mut Stmt) {
            *self.0 |= matches!(s.kind, StmtKind::Return(_));
            walk_stmt(self, s);
        }
        fn visit_expr(&mut self, _: &mut Expr) {}
    }
    walk_block(&mut R(&mut returns), &mut body);
    if returns || l.params.len() != args.len() {
        return None;
    }
    let mut names = Names::default();
    walk_block(&mut names, &mut body);
    if l
        .params
        .iter()
        .zip(args)
        .any(|(p, a)| !simple(a) && names.count(&p.name.name) != 1)
    {
        return None;
    }
    let subst: HashMap<String, Expr> = l
        .params
        .iter()
        .map(|p| p.name.name.clone())
        .zip(args.iter().cloned())
        .collect();
    let mut sub = Subst {
        subst: &subst,
        renames: &HashMap::new(),
        never_null: &HashSet::new(),
    };
    walk_block(&mut sub, &mut body);
    let span = body.span;
    Some(Stmt {
        kind: StmtKind::Block(body),
        span,
    })
}

impl VisitMut for Subst<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        // A lambda argument with a statement body, called as a statement: its statements.
        if let StmtKind::Expr(Expr {
            kind: ExprKind::Call { callee, args },
            ..
        }) = &mut s.kind
            && let ExprKind::Ident(p) = &callee.kind
            && let Some(l) = self.subst.get(p)
            && matches!(&l.kind, ExprKind::Lambda(x) if matches!(x.body, LambdaBody::Block(_)))
        {
            let l = l.clone();
            for a in args.iter_mut() {
                self.visit_expr(a);
            }
            if let Some(b) = reduce_statement(&l, args) {
                *s = b;
                return;
            }
        }
        match &mut s.kind {
            StmtKind::Var(d) => d.items.iter_mut().for_each(|i| self.ident(&mut i.name)),
            StmtKind::For(f) => self.ident(&mut f.binding.name),
            StmtKind::ForIn(f) => {
                self.ident(&mut f.value.name);
                if let Some(k) = &mut f.key {
                    self.ident(&mut k.name);
                }
            }
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        // A lambda argument called: its body.
        if let ExprKind::Call { callee, args } = &mut e.kind
            && let ExprKind::Ident(p) = &callee.kind
            && let Some(l) = self.subst.get(p).filter(|a| lambda(a).is_some())
        {
            for a in args.iter_mut() {
                self.visit_expr(a);
            }
            if let Some(body) = reduce(l, args) {
                *e = body;
                return;
            }
        }
        match &mut e.kind {
            ExprKind::Lambda(l) => l.params.iter_mut().for_each(|p| self.ident(&mut p.name)),
            ExprKind::Function(f) => f.params.iter_mut().for_each(|p| self.ident(&mut p.name)),
            _ => {}
        }
        if let ExprKind::Ident(n) = &e.kind {
            if let Some(a) = self.subst.get(n) {
                // The tree keeps the grouping; the printer adds the parentheses it needs.
                *e = a.clone();
            } else if let Some(r) = self.renames.get(n) {
                e.kind = ExprKind::Ident(r.clone());
            }
            return;
        }
        let param_vs_null = match &e.kind {
            ExprKind::Binary {
                op: op @ (BinaryOp::Eq | BinaryOp::Ne | BinaryOp::StrictEq | BinaryOp::StrictNe),
                left,
                right,
                ..
            } => {
                let function_arg = |x: &Expr| {
                    matches!(&x.kind, ExprKind::Ident(p) if matches!(
                        self.subst.get(p).map(|a| &a.kind),
                        Some(ExprKind::Ident(f)) if self.never_null.contains(f))
                        || self.subst.get(p).is_some_and(|a| matches!(a.kind,
                            ExprKind::Lambda(_) | ExprKind::Function(_))))
                };
                let null = |x: &Expr| matches!(x.kind, ExprKind::Null);
                ((function_arg(left) && null(right)) || (null(left) && function_arg(right)))
                    .then_some(matches!(op, BinaryOp::Ne | BinaryOp::StrictNe))
            }
            _ => None,
        };
        if let Some(b) = param_vs_null {
            e.kind = ExprKind::Bool(b);
            return;
        }
        walk_expr(self, e);
    }
}

/// Block functions named outside a call statement.
struct Refs<'a> {
    fns: &'a HashMap<String, BlockFn>,
    errors: &'a mut Vec<Error>,
}

impl VisitMut for Refs<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &e.kind
            && self.fns.contains_key(n)
        {
            self.errors.push(Error::new(
                format!("@inline {n}: a block function is called as a statement only"),
                e.span,
            ));
        }
        walk_expr(self, e);
    }
}
