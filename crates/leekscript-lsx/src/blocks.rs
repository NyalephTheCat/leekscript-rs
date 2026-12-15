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
//! [`crate::inline`]'s) is a block function: it is called only as a statement, and each call
//! becomes its body in a scope block. Its parameters name the arguments:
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
use crate::tidy::Names;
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
    let mut x = Expand {
        fns: &fns,
        top: &top,
        functions: &functions,
        caller: main,
        depth: 0,
        errors: Vec::new(),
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

/// The variable an assignment target writes, if it is a plain name.
fn target_name(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Ident(n) => Some(n),
        ExprKind::Paren(x) => target_name(x),
        _ => None,
    }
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
            StmtKind::Var(d) => self
                .locals
                .extend(d.items.iter().map(|i| i.name.name.clone())),
            _ => {}
        }
        let lp = matches!(
            s.kind,
            StmtKind::For(_)
                | StmtKind::ForIn(_)
                | StmtKind::ForIt(_)
                | StmtKind::While(_)
                | StmtKind::DoWhile(_)
                | StmtKind::Switch(_)
        );
        match &s.kind {
            StmtKind::For(f) => {
                self.locals.insert(f.binding.name.name.clone());
            }
            StmtKind::ForIn(f) => {
                self.locals.insert(f.value.name.name.clone());
                if let Some(k) = &f.key {
                    self.locals.insert(k.name.name.clone());
                }
            }
            _ => {}
        }
        self.loops += usize::from(lp);
        walk_stmt(self, s);
        self.loops -= usize::from(lp);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        match &e.kind {
            ExprKind::Lambda(_) | ExprKind::Function(_) => {
                self.lambda += 1;
                walk_expr(self, e);
                self.lambda -= 1;
                return;
            }
            ExprKind::Binary { op, left, .. } if op.is_assignment() => {
                if let Some(n) = target_name(left) {
                    self.assigned.insert(n.to_string());
                }
            }
            ExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec,
                operand,
                ..
            }
            | ExprKind::Postfix {
                op: PostfixOp::Inc | PostfixOp::Dec,
                operand,
                ..
            } => {
                if let Some(n) = target_name(operand) {
                    self.assigned.insert(n.to_string());
                }
            }
            _ => {}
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
        match &s.kind {
            StmtKind::Var(d) => self.0.extend(d.items.iter().map(|i| i.name.name.clone())),
            StmtKind::For(f) => {
                self.0.insert(f.binding.name.name.clone());
            }
            StmtKind::ForIn(f) => {
                self.0.insert(f.value.name.name.clone());
                if let Some(k) = &f.key {
                    self.0.insert(k.name.name.clone());
                }
            }
            StmtKind::Function(_) | StmtKind::Class(_) => return,
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_param(&mut self, p: &mut Param) {
        self.0.insert(p.name.name.clone());
        walk_param(self, p);
    }
}

struct Expand<'a> {
    fns: &'a HashMap<String, BlockFn>,
    top: &'a HashSet<String>,
    /// Top-level functions (never null).
    functions: &'a HashSet<String>,
    caller: Caller,
    depth: usize,
    errors: Vec<Error>,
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

/// Whether evaluating `e` may have effects (a call, an assignment, `++`/`--`, `new`).
fn effects(e: &Expr) -> bool {
    struct Any(bool);
    impl VisitMut for Any {
        fn visit_expr(&mut self, e: &mut Expr) {
            match &e.kind {
                ExprKind::Call { .. } => self.0 = true,
                ExprKind::Binary { op, .. } if op.is_assignment() => self.0 = true,
                ExprKind::Unary {
                    op: UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::New,
                    ..
                }
                | ExprKind::Postfix { .. } => self.0 = true,
                _ => walk_expr(self, e),
            }
        }
    }
    let mut a = Any(false);
    a.visit_expr(&mut e.clone());
    a.0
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
                Use::Statement if effects(&e) => Some(StmtKind::Expr(e)),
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
                renames.insert(l.clone(), fresh);
            } else {
                self.caller.names.insert(l.clone(), 1);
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
            } else if simple(a) {
                subst.insert(p.clone(), a.clone());
            } else {
                let fresh = (1..)
                    .map(|k| if k == 1 { p.clone() } else { format!("{p}{k}") })
                    .find(|c| !taken(c, &self.caller) && !f.locals.contains(c))
                    .expect("a free name");
                self.caller.names.insert(fresh.clone(), 1);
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
    /// Function names given as arguments compare unequal to `null`: `then != null` with a
    /// function for `then` is `true` (with `null`, the folding passes take it).
    never_null: &'a HashSet<String>,
}

impl Subst<'_> {
    fn ident(&self, i: &mut Ident) {
        if let Some(n) = self.renames.get(&i.name) {
            i.name = n.clone();
        }
    }
}

impl VisitMut for Subst<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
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
                        Some(ExprKind::Ident(f)) if self.never_null.contains(f)))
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
