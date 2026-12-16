//! Lowering of the version-5-only syntax for a version 4 output.
//!
//! | v5 | v4 |
//! |---|---|
//! | `"a${x}b"` | `"a" + (x) + "b"` (what the v5 lexer itself expands it to) |
//! | `for coll body` (implicit `it`) | `for (var it in coll) body` |
//! | scope block `{ … }` | `if (true) { … }` (a constant condition costs nothing) |
//! | `match (s) { a, b => x, _ => y }` | `s == a \|\| s == b ? x : y` (`s` a variable or literal) |
//! | type parameters, `Box<T>` | removed; a type variable becomes `any` |
//! | type guard `-> p is T` | `-> boolean` |
//!
//! [`to_v5`] does the reverse for the standard library: lsx code calls library functions in
//! their free form (`push(a, x)`, `sqrt(x)`, valid in v4), which v5 removed in favour of
//! methods and namespaces; the v5 output calls the namespace form (`Array.push(a, x)`,
//! `Math.sqrt(x)`), which costs the same as the v4 free call (operations spec §2.4).
//!
//! For a v4 output, v5 namespace calls written in lsx (`Array.push(a, x)`, `Math.sqrt(x)`)
//! become the free functions (`push(a, x)`, `sqrt(x)`).
//! [`methods_to_v4`] does the same for the method form (`s.length()`, `a.push(x)`) when the
//! receiver's type is known (declared, or inferred for a local); a library method name called
//! on a value of unknown type, which no class declares, is an error (v4 would fail at run
//! time).
//!
//! `match` compares with loose equality in v5 and with `==` here: lsx requires patterns of the
//! subject's kind. Modules (`import`, `export`, `package`, `depends`) have no v4 form: lsx
//! programs use `include`, which the compiler bundles.

use leekscript_syntax::ast::*;
use leekscript_syntax::span::Span;

use crate::compile::Error;
use crate::visit::{VisitMut, walk_block, walk_expr, walk_member, walk_program, walk_stmt};

/// Lowers `program` in place; returns what could not be lowered.
pub fn to_v4(program: &mut Program) -> Vec<Error> {
    unshadow(program);
    let mut n = Namespaces {
        scopes: vec![top_names(program)],
        errors: Vec::new(),
    };
    walk_program(&mut n, program);
    let mut l = Lower {
        type_vars: Vec::new(),
        errors: n.errors,
    };
    walk_program(&mut l, program);
    l.errors
}

/// v5 lets a variable shadow a function or a global; v4 refuses it (`VARIABLE_NAME_UNAVAILABLE`
/// for `var` declarations and loop variables; parameters may): such variables are renamed in
/// their scope.
fn unshadow(program: &mut Program) {
    let mut top = std::collections::HashSet::new();
    for s in &program.statements {
        match &s.kind {
            StmtKind::Function(f) => {
                top.insert(f.name.name.clone());
            }
            StmtKind::Global(g) => top.extend(g.items.iter().map(|i| i.name.name.clone())),
            _ => {}
        }
    }
    if top.is_empty() {
        return;
    }
    let mut u = Unshadow {
        top,
        taken: crate::scalars::words(program),
    };
    u.list(&mut program.statements);
    walk_program(&mut u, program);
}

struct Unshadow {
    /// Functions and globals.
    top: std::collections::HashSet<String>,
    /// Every word of the program (new names avoid them).
    taken: std::collections::HashSet<String>,
}

impl Unshadow {
    fn fresh(&mut self, name: &str) -> String {
        let mut k = 1;
        loop {
            let n = format!("{name}_{k}");
            if self.taken.insert(n.clone()) {
                return n;
            }
            k += 1;
        }
    }

    /// Renames the shadowing `var`s of a statement list in the statements after them.
    fn list(&mut self, stmts: &mut [Stmt]) {
        for k in 0..stmts.len() {
            let (head, rest) = stmts.split_at_mut(k + 1);
            let StmtKind::Var(d) = &mut head[k].kind else {
                continue;
            };
            for j in 0..d.items.len() {
                if !self.top.contains(&d.items[j].name.name) {
                    continue;
                }
                let from = d.items[j].name.name.clone();
                let to = self.fresh(&from);
                d.items[j].name.name = to.clone();
                let mut r = RenameIdent {
                    from: &from,
                    to: &to,
                };
                for later in &mut d.items[j + 1..] {
                    if let Some(e) = &mut later.init {
                        r.visit_expr(e);
                    }
                }
                for s in rest.iter_mut() {
                    r.visit_stmt(s);
                }
            }
        }
    }

    /// A loop variable: renamed in the loop.
    fn binding(&mut self, b: &mut ForBinding) -> Option<(String, String)> {
        if matches!(b.decl, ForDecl::None) || !self.top.contains(&b.name.name) {
            return None;
        }
        let from = b.name.name.clone();
        let to = self.fresh(&from);
        b.name.name = to.clone();
        Some((from, to))
    }
}

impl VisitMut for Unshadow {
    fn visit_block(&mut self, b: &mut Block) {
        self.list(&mut b.statements);
        walk_block(self, b);
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &mut s.kind {
            StmtKind::ForIn(f) => {
                let renames: Vec<_> = [f.key.as_mut(), Some(&mut f.value)]
                    .into_iter()
                    .flatten()
                    .filter_map(|b| self.binding(b))
                    .collect();
                for (from, to) in &renames {
                    RenameIdent { from, to }.visit_body(&mut f.body);
                }
            }
            StmtKind::For(f) => {
                if let Some((from, to)) = self.binding(&mut f.binding) {
                    let mut r = RenameIdent {
                        from: &from,
                        to: &to,
                    };
                    r.visit_expr(&mut f.cond);
                    r.visit_expr(&mut f.incr);
                    r.visit_body(&mut f.body);
                }
            }
            _ => {}
        }
        walk_stmt(self, s);
    }
}

/// Renames the variable `from` (`Ident` references) to `to`.
struct RenameIdent<'a> {
    from: &'a str,
    to: &'a str,
}

impl VisitMut for RenameIdent<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &mut e.kind
            && n == self.from
        {
            *n = self.to.to_string();
        }
        walk_expr(self, e);
    }
}

/// Names declared at the top level (they shadow library names everywhere).
fn top_names(program: &Program) -> std::collections::HashSet<String> {
    let mut top = std::collections::HashSet::new();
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

/// v5 namespace calls (`Array.push(a, x)`, `Math.sqrt(x)`, `Number` for `Math`) as the free
/// functions of v4 (`push(a, x)`, `sqrt(x)`: same cost). A namespace function without a v4
/// form is an error. (The method form `a.push(x)` needs the receiver's type: not lowered.)
struct Namespaces {
    scopes: Vec<std::collections::HashSet<String>>,
    errors: Vec<Error>,
}

impl Namespaces {
    fn shadowed(&self, n: &str) -> bool {
        self.scopes.iter().any(|s| s.contains(n))
    }
}

impl VisitMut for Namespaces {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Function(f) = &mut s.kind {
            let scope = locals_of(&mut f.params, &mut f.body);
            self.scopes.push(scope);
            walk_stmt(self, s);
            self.scopes.pop();
            return;
        }
        walk_stmt(self, s);
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        let scope = match &mut m.kind {
            MemberKind::Method { params, body, .. } | MemberKind::Constructor { params, body } => {
                locals_of(params, body)
            }
            MemberKind::Field { .. } => std::collections::HashSet::new(),
        };
        self.scopes.push(scope);
        walk_member(self, m);
        self.scopes.pop();
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Function(f) = &mut e.kind {
            let scope = locals_of(&mut f.params, &mut f.body);
            self.scopes.push(scope);
            walk_expr(self, e);
            self.scopes.pop();
            return;
        }
        walk_expr(self, e);
        let ExprKind::Call { callee, .. } = &mut e.kind else {
            return;
        };
        let ExprKind::Member {
            object,
            name,
            optional: false,
        } = &callee.kind
        else {
            return;
        };
        let ExprKind::Ident(class) = &object.kind else {
            return;
        };
        if self.shadowed(class) {
            return;
        }
        let class = if class == "Number" { "Math" } else { class };
        let v5 = |d: &&leekscript_runtime::stdlib::FnDef| {
            d.class == Some(class)
                && d.method_name() == name.name
                && d.since <= 5
                && d.until.is_none_or(|(u, _)| u >= 5)
        };
        let Some(def) = leekscript_runtime::stdlib::FUNCTIONS.iter().find(v5) else {
            return;
        };
        if def.since <= 4 && def.until.is_none_or(|(u, _)| u >= 4) {
            let span = callee.span;
            callee.kind = ExprKind::Ident(def.name.to_string());
            callee.span = span;
        } else {
            self.errors.push(Error::new(
                format!("{class}.{} has no LeekScript 4 form", name.name),
                callee.span,
            ));
        }
    }
}

/// Rewrites the free calls of library functions v5 removed into their v5 form; returns the
/// calls that have none.
pub fn to_v5(program: &mut Program) -> Vec<Error> {
    // Names declared at the top level shadow library functions everywhere.
    let mut top = std::collections::HashSet::new();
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
    let mut l = Stdlib5 {
        scopes: vec![top],
        classes: Vec::new(),
        members: Vec::new(),
        errors: Vec::new(),
    };
    walk_program(&mut l, program);
    l.errors
}

/// Every local name a function body declares (parameters, variables, loop variables, nested
/// lambdas' parameters): a conservative scope for the body.
#[derive(Default)]
struct Declared(std::collections::HashSet<String>);

impl VisitMut for Declared {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &s.kind {
            StmtKind::Var(v) => self.0.extend(v.items.iter().map(|i| i.name.name.clone())),
            StmtKind::For(f) => {
                self.0.insert(f.binding.name.name.clone());
            }
            StmtKind::ForIn(f) => {
                self.0.insert(f.value.name.name.clone());
                if let Some(k) = &f.key {
                    self.0.insert(k.name.name.clone());
                }
            }
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_param(&mut self, p: &mut Param) {
        self.0.insert(p.name.name.clone());
        crate::visit::walk_param(self, p);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Lambda(l) = &e.kind {
            self.0.extend(l.params.iter().map(|p| p.name.name.clone()));
        }
        walk_expr(self, e);
    }
}

/// Every local name a statement declares, at any depth (see `Declared`).
pub(crate) fn declared_in(s: &mut Stmt) -> std::collections::HashSet<String> {
    let mut d = Declared::default();
    d.visit_stmt(s);
    d.0
}

pub(crate) fn locals_of(
    params: &mut [Param],
    body: &mut Block,
) -> std::collections::HashSet<String> {
    let mut d = Declared::default();
    for p in params.iter_mut() {
        d.visit_param(p);
    }
    d.visit_block(body);
    d.0
}

/// Class members by name: `None` for a field (any call shadows), else the arities
/// (min, max parameters) of the methods of that name (methods are found by name and arity).
pub(crate) type Members = std::collections::HashMap<String, Option<Vec<(usize, usize)>>>;

pub(crate) fn add_member(m: &mut Members, member: &MemberKind) {
    match member {
        MemberKind::Field { name, .. } => {
            m.insert(name.name.clone(), None);
        }
        MemberKind::Method { name, params, .. } => {
            let max = params.len();
            let min = params.iter().filter(|p| p.default.is_none()).count();
            if let Some(v) = m
                .entry(name.name.clone())
                .or_insert_with(|| Some(Vec::new()))
            {
                v.push((min, max))
            }
        }
        MemberKind::Constructor { .. } => {}
    }
}

pub(crate) fn member_shadows(m: &Members, name: &str, args: usize) -> bool {
    match m.get(name) {
        None => false,
        Some(None) => true,
        Some(Some(arities)) => arities.iter().any(|&(lo, hi)| lo <= args && args <= hi),
    }
}

struct Stdlib5 {
    /// Names in scope that shadow library functions: top level, then members and locals.
    scopes: Vec<std::collections::HashSet<String>>,
    /// Members of the classes being visited: (static, instance) members.
    classes: Vec<(Members, Members)>,
    /// Members visible in the member being visited.
    members: Vec<Members>,
    errors: Vec<Error>,
}

impl VisitMut for Stdlib5 {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &mut s.kind {
            StmtKind::Function(f) => {
                let scope = locals_of(&mut f.params, &mut f.body);
                self.scopes.push(scope);
                walk_stmt(self, s);
                self.scopes.pop();
            }
            StmtKind::Class(c) => {
                // Members are called implicitly inside their class: static members everywhere
                // in it, instance members in instance methods and constructors (syntax spec
                // §7.3).
                let (mut st, mut inst) = (Members::new(), Members::new());
                for m in &c.members {
                    if m.static_span.is_some() {
                        add_member(&mut st, &m.kind);
                    } else {
                        add_member(&mut inst, &m.kind);
                    }
                }
                self.classes.push((st, inst));
                walk_stmt(self, s);
                self.classes.pop();
            }
            _ => walk_stmt(self, s),
        }
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        let scope = match &mut m.kind {
            MemberKind::Method { params, body, .. } | MemberKind::Constructor { params, body } => {
                locals_of(params, body)
            }
            MemberKind::Field { .. } => std::collections::HashSet::new(),
        };
        let mut visible = Members::new();
        if let Some((st, inst)) = self.classes.last() {
            visible.extend(st.iter().map(|(k, v)| (k.clone(), v.clone())));
            if m.static_span.is_none() {
                for (k, v) in inst {
                    match (visible.get_mut(k), v) {
                        (Some(Some(a)), Some(b)) => a.extend(b.iter().copied()),
                        _ => {
                            visible.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
        }
        self.scopes.push(scope);
        self.members.push(visible);
        walk_member(self, m);
        self.members.pop();
        self.scopes.pop();
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        let scope = match &mut e.kind {
            ExprKind::Function(f) => Some(locals_of(&mut f.params, &mut f.body)),
            _ => None,
        };
        let pushed = scope.is_some();
        if let Some(sc) = scope {
            self.scopes.push(sc);
        }
        walk_expr(self, e);
        if pushed {
            self.scopes.pop();
        }
        let ExprKind::Call { callee, args } = &mut e.kind else {
            return;
        };
        let ExprKind::Ident(name) = &callee.kind else {
            return;
        };
        if self.scopes.iter().any(|s| s.contains(name))
            || self
                .members
                .last()
                .is_some_and(|m| member_shadows(m, name, args.len()))
        {
            return;
        }
        use leekscript_runtime::stdlib::{Lookup, lookup};
        let span = callee.span;
        match lookup(name, 5) {
            Lookup::Removed {
                replacement: Some(r),
            } => {
                callee.kind = match r.split_once('.') {
                    Some((class, method)) => ExprKind::Member {
                        object: Box::new(Expr {
                            kind: ExprKind::Ident(class.into()),
                            span,
                        }),
                        name: ident(method, span),
                        optional: false,
                    },
                    None => ExprKind::Ident(r),
                };
            }
            Lookup::Removed { replacement: None } => self
                .errors
                .push(Error::new(format!("{name} has no LeekScript 5 form"), span)),
            _ => {}
        }
    }
}

struct Lower {
    /// Type variables in scope (function and class type parameters).
    type_vars: Vec<Vec<String>>,
    errors: Vec<Error>,
}

impl Lower {
    fn is_type_var(&self, name: &str) -> bool {
        self.type_vars.iter().flatten().any(|v| v == name)
    }
}

fn any_type(span: Span) -> TypeExpr {
    TypeExpr {
        kind: TypeKind::Named("any".into()),
        span,
    }
}

fn ident(name: &str, span: Span) -> Ident {
    Ident {
        name: name.into(),
        span,
    }
}

impl VisitMut for Lower {
    fn visit_type(&mut self, t: &mut TypeExpr) {
        match &mut t.kind {
            TypeKind::Named(n) if self.is_type_var(n) => *t = any_type(t.span),
            TypeKind::Generic { name, .. } => {
                t.kind = TypeKind::Named(std::mem::take(name));
            }
            TypeKind::Array(Some(x)) | TypeKind::Set(Some(x)) | TypeKind::Nullable(x) => {
                self.visit_type(x)
            }
            TypeKind::Map(Some((k, v))) => {
                self.visit_type(k);
                self.visit_type(v);
            }
            TypeKind::Function { params, ret, .. } => {
                for p in params {
                    self.visit_type(p);
                }
                if let Some(r) = ret {
                    self.visit_type(r);
                }
            }
            TypeKind::Union(list) => {
                for x in list {
                    self.visit_type(x);
                }
            }
            _ => {}
        }
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        if let MemberKind::Method { ret, guard, .. } = &mut m.kind
            && let Some((p, _)) = guard.take()
        {
            *ret = Some(TypeExpr {
                kind: TypeKind::Named("boolean".into()),
                span: p.span,
            });
        }
        walk_member(self, m);
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        let span = s.span;
        match &mut s.kind {
            StmtKind::ForIt(f) => {
                let iterable = std::mem::replace(
                    &mut f.iterable,
                    Expr {
                        kind: ExprKind::Null,
                        span,
                    },
                );
                let body = std::mem::replace(&mut f.body, Body::Empty(span));
                s.kind = StmtKind::ForIn(Box::new(ForInStmt {
                    key: None,
                    value: ForBinding {
                        decl: ForDecl::Var(f.for_span),
                        reference: None,
                        name: ident("it", f.for_span),
                    },
                    iterable,
                    body,
                }));
            }
            StmtKind::Block(b) => {
                let block = std::mem::replace(
                    b,
                    Block {
                        statements: Vec::new(),
                        span,
                    },
                );
                s.kind = StmtKind::If(IfStmt {
                    cond: Expr {
                        kind: ExprKind::Bool(true),
                        span,
                    },
                    then_body: Body::Block(block),
                    else_branch: None,
                });
            }
            StmtKind::Function(f) => {
                self.type_vars
                    .push(f.type_params.drain(..).map(|i| i.name).collect());
                if let Some(ReturnSpec::Guard { param, .. }) = &f.ret {
                    f.ret = Some(ReturnSpec::Type(TypeExpr {
                        kind: TypeKind::Named("boolean".into()),
                        span: param.span,
                    }));
                }
                walk_stmt(self, s);
                self.type_vars.pop();
                return;
            }
            StmtKind::Class(c) => {
                self.type_vars
                    .push(c.type_params.drain(..).map(|i| i.name).collect());
                walk_stmt(self, s);
                self.type_vars.pop();
                return;
            }
            StmtKind::Import(_)
            | StmtKind::Export(_)
            | StmtKind::Package(_)
            | StmtKind::Depends(_) => {
                self.errors.push(Error::new(
                    "modules have no LeekScript 4 form: use include",
                    span,
                ));
                return;
            }
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        let span = e.span;
        match &mut e.kind {
            ExprKind::Template(parts) => {
                let mut acc: Option<Expr> = None;
                for p in parts.drain(..) {
                    let x = match p {
                        TemplatePart::Text(s, sp) => Expr {
                            kind: ExprKind::String(s),
                            span: sp,
                        },
                        TemplatePart::Expr(x) => x,
                    };
                    acc = Some(match acc {
                        None => x,
                        Some(left) => Expr {
                            span: left.span.to(x.span),
                            kind: ExprKind::Binary {
                                op: BinaryOp::Add,
                                op_span: Span::empty(x.span.start as usize),
                                left: Box::new(left),
                                right: Box::new(x),
                            },
                        },
                    });
                }
                if let Some(a) = acc {
                    *e = Expr {
                        kind: ExprKind::Paren(Box::new(a)),
                        span,
                    };
                }
            }
            ExprKind::Match(m) => {
                if !matches!(
                    m.subject.kind,
                    ExprKind::Ident(_)
                        | ExprKind::This
                        | ExprKind::Number(_)
                        | ExprKind::String(_)
                        | ExprKind::Bool(_)
                        | ExprKind::Null
                ) {
                    self.errors.push(Error::new(
                        "match on a computed value: assign it to a variable first (LeekScript 4 has no match)",
                        m.subject.span,
                    ));
                    return;
                }
                let subject = m.subject.clone();
                let mut result = Expr {
                    kind: ExprKind::Null,
                    span,
                };
                let tested: Vec<&MatchArm> =
                    m.arms.iter().filter(|a| a.patterns.is_some()).collect();
                if tested.len() > crate::chain::MAX_DEPTH {
                    // Too deep a chain for the official compiler: a tree on integer keys.
                    let keys: Option<Vec<(Vec<i64>, Expr)>> = tested
                        .iter()
                        .map(|a| {
                            let ps = a.patterns.as_ref().expect("tested");
                            let ks: Option<Vec<i64>> =
                                ps.iter().map(crate::chain::int_key).collect();
                            Some((ks?, a.value.clone()))
                        })
                        .collect();
                    let Some(keys) = keys else {
                        self.errors.push(Error::new(
                            format!(
                                "match of {} arms with patterns other than integers: \
                                 LeekScript 4 refuses its chain of ternaries (CODE_TOO_LARGE); \
                                 split it (an optimised build makes a statement match a \
                                 switch)",
                                tested.len()
                            ),
                            span,
                        ));
                        return;
                    };
                    let otherwise = m.arms.iter().find(|a| a.patterns.is_none()).map_or(
                        Expr {
                            kind: ExprKind::Null,
                            span,
                        },
                        |a| a.value.clone(),
                    );
                    let test = |op: BinaryOp, k: i64| Expr {
                        span,
                        kind: ExprKind::Binary {
                            op,
                            op_span: Span::empty(span.start as usize),
                            left: Box::new(subject.clone()),
                            right: Box::new(crate::comptime::number(
                                k.unsigned_abs().to_string(),
                                k < 0,
                                NumberValue::Integer(k),
                                span,
                            )),
                        },
                    };
                    let mut linear = |arms: Vec<(Vec<i64>, Expr)>| {
                        let mut chain = otherwise.clone();
                        for (ks, value) in arms.into_iter().rev() {
                            let Some(cond) =
                                ks.into_iter()
                                    .map(|k| test(BinaryOp::Eq, k))
                                    .reduce(|a, b| Expr {
                                        span,
                                        kind: ExprKind::Binary {
                                            op: BinaryOp::Or,
                                            op_span: Span::empty(span.start as usize),
                                            left: Box::new(a),
                                            right: Box::new(b),
                                        },
                                    })
                            else {
                                continue;
                            };
                            chain = Expr {
                                span,
                                kind: ExprKind::Ternary {
                                    cond: Box::new(cond),
                                    then: Box::new(value),
                                    otherwise: Box::new(chain),
                                },
                            };
                        }
                        Expr {
                            kind: ExprKind::Paren(Box::new(chain)),
                            span,
                        }
                    };
                    *e = crate::chain::balanced(keys, &|k| test(BinaryOp::Lt, k), &mut linear);
                    return;
                }
                // `_` is taken when no other arm matches, wherever it is written: last.
                let arms: Vec<&MatchArm> = {
                    let mut v: Vec<&MatchArm> =
                        m.arms.iter().filter(|a| a.patterns.is_some()).collect();
                    v.extend(m.arms.iter().find(|a| a.patterns.is_none()));
                    v
                };
                for arm in arms.into_iter().rev() {
                    result = match &arm.patterns {
                        None => arm.value.clone(),
                        Some(ps) => {
                            let mut cond: Option<Expr> = None;
                            for p in ps {
                                let test = Expr {
                                    span: p.span,
                                    kind: ExprKind::Binary {
                                        op: BinaryOp::Eq,
                                        op_span: Span::empty(p.span.start as usize),
                                        left: Box::new(subject.clone()),
                                        right: Box::new(p.clone()),
                                    },
                                };
                                cond = Some(match cond {
                                    None => test,
                                    Some(c) => Expr {
                                        span: c.span.to(test.span),
                                        kind: ExprKind::Binary {
                                            op: BinaryOp::Or,
                                            op_span: Span::empty(test.span.start as usize),
                                            left: Box::new(c),
                                            right: Box::new(test),
                                        },
                                    },
                                });
                            }
                            match cond {
                                None => result,
                                Some(c) => Expr {
                                    span: arm.span,
                                    kind: ExprKind::Ternary {
                                        cond: Box::new(c),
                                        then: Box::new(arm.value.clone()),
                                        otherwise: Box::new(result),
                                    },
                                },
                            }
                        }
                    };
                }
                *e = Expr {
                    kind: ExprKind::Paren(Box::new(result)),
                    span,
                };
            }
            _ => {}
        }
    }
}

/// The v5 method form of library functions (`s.length()`, `xs.push(x)`) as the free
/// functions of v4 (`length(s)`, `push(xs, x)`), by the receiver's static type.
pub fn methods_to_v4(program: &mut Program, source: &str, strict: bool) -> Vec<Error> {
    use leekscript_analysis::{NodeId, Type, analyze_program};
    use leekscript_runtime::stdlib::{FUNCTIONS, Receiver, lookup_method};
    use std::collections::{HashMap, HashSet};

    /// Names some class declares (a method or a field): `x.name()` may be one of them.
    #[derive(Default)]
    struct Members(HashSet<String>);
    impl VisitMut for Members {
        fn visit_member(&mut self, m: &mut ClassMember) {
            if let MemberKind::Method { name, .. } | MemberKind::Field { name, .. } = &m.kind {
                self.0.insert(name.name.clone());
            }
            walk_member(self, m);
        }
    }

    struct Plan<'a> {
        classes: crate::operators::Classes<'a>,
        members: &'a HashSet<String>,
        rewrites: HashMap<NodeId, &'static str>,
        errors: Vec<Error>,
    }
    impl VisitMut for Plan<'_> {
        fn visit_expr(&mut self, e: &mut Expr) {
            walk_expr(self, e);
            let ExprKind::Call { callee, .. } = &e.kind else {
                return;
            };
            let ExprKind::Member {
                object,
                name,
                optional: false,
            } = &callee.kind
            else {
                return;
            };
            if self.members.contains(&name.name) {
                return;
            }
            let receiver = match self.classes.type_of(object) {
                Some(Type::Str) => Some(Receiver::String),
                Some(Type::Int | Type::Real | Type::Big) => Some(Receiver::Number),
                Some(Type::Array(_)) => Some(Receiver::Array),
                Some(Type::Map(..)) => Some(Receiver::Map),
                Some(Type::Set(_)) => Some(Receiver::Set),
                Some(Type::Interval(_)) => Some(Receiver::Interval),
                Some(Type::Any) | None => None,
                // A class instance, a class value (namespace call), a function…
                Some(_) => return,
            };
            let Some(r) = receiver else {
                // A library method on a value of unknown type.
                if FUNCTIONS
                    .iter()
                    .any(|d| d.receiver.is_some() && d.method_name() == name.name)
                {
                    self.errors.push(Error::new(
                        format!(
                            "`.{}()`: the type of this value is not known, and LeekScript 4 \
                             has no method form (declare its type)",
                            name.name
                        ),
                        name.span,
                    ));
                }
                return;
            };
            match lookup_method(r, &name.name, 5) {
                Some(d) if d.since <= 4 && d.until.is_none_or(|(u, _)| u >= 4) => {
                    self.rewrites.insert(NodeId::of(e), d.name);
                }
                Some(_) => self.errors.push(Error::new(
                    format!("`.{}()` has no LeekScript 4 form", name.name),
                    name.span,
                )),
                None => {}
            }
        }
    }

    struct Apply(HashMap<NodeId, &'static str>);
    impl VisitMut for Apply {
        fn visit_expr(&mut self, e: &mut Expr) {
            if let Some(f) = self.0.get(&NodeId::of(e)).copied()
                && let ExprKind::Call { callee, args } = &mut e.kind
            {
                let span = match &callee.kind {
                    ExprKind::Member { name, .. } => name.span,
                    _ => callee.span,
                };
                let old = std::mem::replace(
                    &mut **callee,
                    Expr {
                        kind: ExprKind::Ident(f.to_string()),
                        span,
                    },
                );
                if let ExprKind::Member { object, .. } = old.kind {
                    args.insert(0, *object);
                }
            }
            walk_expr(self, e);
        }
    }

    let mut members = Members::default();
    walk_program(&mut members, program);
    let a = analyze_program(program, source, 5, strict);
    let operators = HashMap::new();
    let locals = crate::operators::infer_locals(program, &a, &operators);
    let mut plan = Plan {
        classes: crate::operators::Classes {
            a: &a,
            locals: &locals,
            operators: &operators,
        },
        members: &members.0,
        rewrites: HashMap::new(),
        errors: Vec::new(),
    };
    walk_program(&mut plan, program);
    let errors = plan.errors;
    if !plan.rewrites.is_empty() {
        walk_program(&mut Apply(plan.rewrites), program);
    }
    errors
}
