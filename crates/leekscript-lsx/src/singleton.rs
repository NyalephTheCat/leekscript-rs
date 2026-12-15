//! Classes with a single instance as static members.
//!
//! Reading or writing a field costs one operation more than a static field (implicit `this`
//! included), and `o.m()` one more than `C.m()`; inside the class an implicit call costs the
//! same for both (leekwars-bloom `docs/bench.md` Q1, Q3, Q8). A class whose only instance is
//! made by `global G = new C(args)` (or `C(args)`), and used only through member accesses
//! (`G.f`, `G.m(…)`, `this.f`, `this.m(…)`), becomes a class of statics:
//!
//! - instance fields become static fields (no initialiser), instance methods static methods;
//! - the constructor becomes `static __lsxInit(args)`: the field initialisers as assignments,
//!   in order, then its body; `global G = C.__lsxInit(args)` keeps the once-only timing of a
//!   global's initialisation (a `var` at the top level would make a new object every turn, so
//!   it is not taken);
//! - `G.x` and `this.x` become `C.x`, `this.m(…)` the implicit `m(…)` when no local and no
//!   top-level function has that name (v4 resolves an implicit call to a function first).
//!
//! Conditions, all checked by name over the whole program: the class has no parent, no
//! subclass, no type parameters and no `final` instance field, its instance and static members
//! have different names; its name appears once (the construction: no type, `instanceof`,
//! reflection or string mentions it); `G` is declared once and every use is a member access to
//! a field or a call of a method; `this` likewise; a constructor matches the argument count
//! (or there is none and no argument).

use std::collections::{HashMap, HashSet};

use leekscript_syntax::ast::*;
use leekscript_syntax::span::Span;

use crate::visit::*;

/// Name of the generated initialiser.
pub const INIT: &str = "__lsxInit";

/// Rewrites every single-instance class; returns how many.
pub fn run(program: &mut Program) -> usize {
    let mut n = 0;
    let mut refused = HashSet::new();
    while let Some(plan) = find(program, &refused) {
        if apply(program, &plan) {
            n += 1;
        } else {
            refused.insert(plan.class.clone());
        }
    }
    n
}

#[derive(Default)]
struct Census {
    idents: HashMap<String, usize>,
    /// Member accesses `x.name` by receiver `x` (`this` as "this"): (name, is a callee).
    receivers: HashMap<String, Vec<(String, bool)>>,
    this_uses: usize,
    supers: bool,
    types: HashSet<String>,
    strings: HashSet<String>,
    /// Names declared as locals, parameters, loop variables.
    locals: HashSet<String>,
    functions: HashSet<String>,
    /// The next member visited is a callee.
    callee: bool,
}

impl VisitMut for Census {
    fn visit_expr(&mut self, e: &mut Expr) {
        let callee = std::mem::take(&mut self.callee);
        match &e.kind {
            ExprKind::Ident(n) => *self.idents.entry(n.clone()).or_default() += 1,
            ExprKind::This => self.this_uses += 1,
            ExprKind::Super => self.supers = true,
            ExprKind::String(s) => {
                self.strings.insert(s.value.clone());
            }
            ExprKind::Call { callee: c, .. } => {
                self.callee = matches!(c.kind, ExprKind::Member { .. });
            }
            ExprKind::Member { object, name, .. } => {
                let key = match &object.kind {
                    ExprKind::Ident(x) => Some(x.clone()),
                    ExprKind::This => Some("this".to_string()),
                    _ => None,
                };
                if let Some(k) = key {
                    self.receivers
                        .entry(k)
                        .or_default()
                        .push((name.name.clone(), callee));
                }
            }
            ExprKind::Function(f) => {
                for p in &f.params {
                    self.locals.insert(p.name.name.clone());
                }
            }
            ExprKind::Lambda(l) => {
                for p in &l.params {
                    self.locals.insert(p.name.name.clone());
                }
            }
            _ => {}
        }
        walk_expr(self, e);
        self.callee = false;
    }

    fn visit_type(&mut self, t: &mut TypeExpr) {
        let mut names = HashSet::new();
        crate::shake::type_names(t, &mut names);
        self.types.extend(names);
    }

    fn visit_param(&mut self, p: &mut Param) {
        self.locals.insert(p.name.name.clone());
        walk_param(self, p);
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &s.kind {
            StmtKind::Var(d) => {
                for i in &d.items {
                    self.locals.insert(i.name.name.clone());
                }
            }
            StmtKind::For(f) => {
                self.locals.insert(f.binding.name.name.clone());
            }
            StmtKind::ForIn(f) => {
                self.locals.insert(f.value.name.name.clone());
                if let Some(k) = &f.key {
                    self.locals.insert(k.name.name.clone());
                }
            }
            StmtKind::Function(f) => {
                self.functions.insert(f.name.name.clone());
            }
            _ => {}
        }
        walk_stmt(self, s);
    }
}

struct Plan {
    class: String,
    global: String,
    /// Index of the global's statement and item.
    at: (usize, usize),
}

/// The construction `new C(args)` / `C(args)`: `C` and the arguments.
fn construction(e: &Expr) -> Option<(&str, &[Expr])> {
    let call = match &e.kind {
        ExprKind::Unary {
            op: UnaryOp::New,
            operand,
            ..
        } => operand,
        _ => e,
    };
    match &call.kind {
        ExprKind::Call { callee, args } => match &callee.kind {
            ExprKind::Ident(c) => Some((c, args)),
            _ => None,
        },
        _ => None,
    }
}

/// Instance fields and methods of a class, if it may be made static (see the module doc).
fn instance_members(c: &ClassDecl) -> Option<(HashSet<String>, HashSet<String>)> {
    let mut fields = HashSet::new();
    let mut methods = HashSet::new();
    let mut statics = HashSet::new();
    for m in &c.members {
        let (n, field) = match &m.kind {
            MemberKind::Field { name, .. } => (&name.name, true),
            MemberKind::Method { name, .. } => (&name.name, false),
            MemberKind::Constructor { .. } => continue,
        };
        if m.static_span.is_some() {
            statics.insert(n.clone());
        } else if field {
            if m.final_span.is_some() {
                return None;
            }
            fields.insert(n.clone());
        } else {
            methods.insert(n.clone());
        }
    }
    let clash = fields.iter().chain(&methods).any(|n| statics.contains(n))
        || fields.intersection(&methods).next().is_some()
        || [&fields, &methods, &statics]
            .iter()
            .any(|s| s.contains(INIT));
    (!clash).then_some((fields, methods))
}

fn find(program: &mut Program, refused: &HashSet<String>) -> Option<Plan> {
    let mut census = Census::default();
    walk_program(&mut census, program);
    let parents: HashSet<String> = program
        .statements
        .iter()
        .filter_map(|s| match &s.kind {
            StmtKind::Class(c) => c.extends.as_ref().map(|p| p.name.clone()),
            _ => None,
        })
        .collect();
    for i in 0..program.statements.len() {
        let StmtKind::Class(c) = &mut program.statements[i].kind else {
            continue;
        };
        let name = c.name.name.clone();
        if refused.contains(&name)
            || c.extends.is_some()
            || parents.contains(&name)
            || !c.type_params.is_empty()
            || c.enum_constants.is_some()
            || census.idents.get(&name) != Some(&1)
            || census.receivers.contains_key(&name)
            || census.types.contains(&name)
            || census.strings.contains(&name)
            || census.locals.contains(&name)
        {
            continue;
        }
        let Some((fields, methods)) = instance_members(c) else {
            continue;
        };
        let member_ok = |(n, call): &(String, bool)| {
            if *call {
                methods.contains(n)
            } else {
                fields.contains(n)
            }
        };
        // `this`: only member accesses.
        let mut inside = Census::default();
        for m in &mut c.members {
            walk_member(&mut inside, m);
        }
        let this = inside.receivers.get("this").cloned().unwrap_or_default();
        if inside.supers || inside.this_uses != this.len() || !this.iter().all(member_ok) {
            continue;
        }
        // The construction: a global's initialiser; the global used through members only.
        let Some(at) = program_global(program, &name) else {
            continue;
        };
        let StmtKind::Global(g) = &program.statements[at.0].kind else {
            continue;
        };
        let global = g.items[at.1].name.name.clone();
        let uses = census.receivers.get(&global).cloned().unwrap_or_default();
        if census.idents.get(&global).copied().unwrap_or(0) != uses.len()
            || census.locals.contains(&global)
            || census.functions.contains(&global)
            || !uses.iter().all(member_ok)
        {
            continue;
        }
        return Some(Plan {
            class: name,
            global,
            at,
        });
    }
    None
}

/// The (statement, item) of the top-level `global` initialised with the construction of `c`.
fn program_global(program: &Program, c: &str) -> Option<(usize, usize)> {
    for (i, s) in program.statements.iter().enumerate() {
        if let StmtKind::Global(g) = &s.kind {
            for (j, item) in g.items.iter().enumerate() {
                if item
                    .init
                    .as_ref()
                    .and_then(construction)
                    .is_some_and(|(k, _)| k == c)
                {
                    return Some((i, j));
                }
            }
        }
    }
    None
}

fn ident(n: &str, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Ident(n.to_string()),
        span,
    }
}

fn member(object: Expr, name: &str, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Member {
            object: Box::new(object),
            name: Ident {
                name: name.to_string(),
                span,
            },
            optional: false,
        },
        span,
    }
}

/// Rewrites `this.x` (and `G.x` for the global `G`) to `C.x`.
struct Rewrite<'a> {
    class: &'a str,
    global: Option<&'a str>,
}

impl VisitMut for Rewrite<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        if let ExprKind::Member {
            object,
            optional: false,
            ..
        } = &mut e.kind
        {
            let hit = match &object.kind {
                ExprKind::This => true,
                ExprKind::Ident(g) => Some(g.as_str()) == self.global,
                _ => false,
            };
            if hit {
                object.kind = ExprKind::Ident(self.class.to_string());
            }
        }
    }
}

/// Rewrites `this.m(args)` in `body` to the implicit or the class-qualified call, then every
/// `this.x` to `C.x`.
fn rewrite_body(
    body: &mut Block,
    class: &str,
    methods: &HashSet<String>,
    functions: &HashSet<String>,
) {
    struct Calls<'a> {
        class: &'a str,
        methods: &'a HashSet<String>,
        taken: HashSet<String>,
    }
    impl VisitMut for Calls<'_> {
        fn visit_expr(&mut self, e: &mut Expr) {
            walk_expr(self, e);
            let span = e.span;
            if let ExprKind::Call { callee, .. } = &mut e.kind
                && let ExprKind::Member {
                    object,
                    name,
                    optional: false,
                } = &callee.kind
                && matches!(object.kind, ExprKind::This)
                && self.methods.contains(&name.name)
            {
                let n = name.name.clone();
                let cspan = callee.span;
                **callee = if self.taken.contains(&n) {
                    member(ident(self.class, span), &n, cspan)
                } else {
                    ident(&n, cspan)
                };
            }
        }
    }
    let mut census = Census::default();
    census.visit_block(body);
    let mut taken = census.locals;
    taken.extend(functions.iter().cloned());
    let mut calls = Calls {
        class,
        methods,
        taken,
    };
    calls.visit_block(body);
    Rewrite {
        class,
        global: None,
    }
    .visit_block(body);
}

fn apply(program: &mut Program, plan: &Plan) -> bool {
    let mut census = Census::default();
    walk_program(&mut census, program);
    let functions = census.functions;
    // The construction's arguments.
    let args: Vec<Expr> = {
        let StmtKind::Global(g) = &program.statements[plan.at.0].kind else {
            return false;
        };
        let init = g.items[plan.at.1].init.as_ref().expect("an initialiser");
        construction(init).expect("a construction").1.to_vec()
    };
    let Some(ci) = program
        .statements
        .iter()
        .position(|s| matches!(&s.kind, StmtKind::Class(c) if c.name.name == plan.class))
    else {
        return false;
    };
    {
        let StmtKind::Class(c) = &mut program.statements[ci].kind else {
            unreachable!()
        };
        // The constructor for the arguments.
        let ctors: Vec<usize> = c
            .members
            .iter()
            .enumerate()
            .filter(|(_, m)| matches!(m.kind, MemberKind::Constructor { .. }))
            .map(|(i, _)| i)
            .collect();
        let chosen = ctors.iter().copied().find(|&i| {
            matches!(&c.members[i].kind, MemberKind::Constructor { params, .. } if params.len() == args.len() && params.iter().all(|p| p.default.is_none()))
        });
        if chosen.is_none() && (!ctors.is_empty() || !args.is_empty()) {
            return false;
        }
        let methods: HashSet<String> = c
            .members
            .iter()
            .filter(|m| m.static_span.is_none())
            .filter_map(|m| match &m.kind {
                MemberKind::Method { name, .. } => Some(name.name.clone()),
                _ => None,
            })
            .collect();
        let span = c.name.span;
        // The initialiser: field initialisers, then the constructor's body.
        let mut init_body: Vec<Stmt> = Vec::new();
        let (mut params, mut ctor_body) = (Vec::new(), Vec::new());
        if let Some(i) = chosen
            && let MemberKind::Constructor { params: p, body } = &c.members[i].kind
        {
            params = p.clone();
            ctor_body = body.statements.clone();
        }
        let class = plan.class.clone();
        for m in &mut c.members {
            if m.static_span.is_some() {
                continue;
            }
            match &mut m.kind {
                MemberKind::Field { name, init, .. } => {
                    if let Some(e) = init.take() {
                        let espan = e.span;
                        init_body.push(Stmt {
                            kind: StmtKind::Expr(Expr {
                                kind: ExprKind::Binary {
                                    op: BinaryOp::Assign,
                                    op_span: Span::empty(espan.start as usize),
                                    left: Box::new(member(ident(&class, espan), &name.name, espan)),
                                    right: Box::new(e),
                                },
                                span: espan,
                            }),
                            span: espan,
                        });
                    }
                    m.static_span = Some(Span::empty(m.span.start as usize));
                }
                MemberKind::Method { body, .. } => {
                    rewrite_body(body, &class, &methods, &functions);
                    m.static_span = Some(Span::empty(m.span.start as usize));
                }
                MemberKind::Constructor { .. } => {}
            }
        }
        c.members
            .retain(|m| !matches!(m.kind, MemberKind::Constructor { .. }));
        init_body.extend(ctor_body);
        let mut body = Block {
            statements: init_body,
            span,
        };
        rewrite_body(&mut body, &class, &methods, &functions);
        c.members.push(ClassMember {
            annotations: Vec::new(),
            access: None,
            static_span: Some(Span::empty(span.start as usize)),
            final_span: None,
            kind: MemberKind::Method {
                ret: None,
                name: Ident {
                    name: INIT.to_string(),
                    span,
                },
                params,
                guard: None,
                body,
            },
            span,
        });
    }
    // `G.x` → `C.x` everywhere; the global's initialiser calls the initialiser.
    walk_program(
        &mut Rewrite {
            class: &plan.class,
            global: Some(&plan.global),
        },
        program,
    );
    if let StmtKind::Global(gd) = &mut program.statements[plan.at.0].kind {
        let item = &mut gd.items[plan.at.1];
        let span = item.span;
        item.init = Some(Expr {
            kind: ExprKind::Call {
                callee: Box::new(member(ident(&plan.class, span), INIT, span)),
                args,
            },
            span,
        });
    }
    true
}
