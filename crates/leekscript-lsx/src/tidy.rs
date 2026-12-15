//! Output tidying, after every other pass: the same program, easier to read.
//!
//! - Scope blocks (`{ … }`, and `if (true) { … }`, their v4 form, made by unrolling, `@define`
//!   branches and inlining) are spliced into the enclosing statement list. Their variables
//!   keep their names when nothing else in the program uses them (the first of sibling blocks
//!   declaring the same name keeps it), others get the first free `name2`, `name3`, …
//!   Blocks declaring functions, classes or globals, or holding lambdas, stay.
//! - Parentheses around atoms (names, literals, `a[k]` on a name) go: the printer adds those
//!   precedence needs.
//!
//! - Locals the optimiser made take the name of what they hold (`__lsxT1_band_3` → `band_3`)
//!   where nothing else uses it.
//!
//! None changes what runs: a constant `if` and a block cost nothing, and parentheses and names
//! are not operations.

use std::collections::{HashMap, HashSet};

use leekscript_syntax::Program;
use leekscript_syntax::ast::*;

use crate::visit::{VisitMut, walk_block, walk_expr, walk_param, walk_program, walk_stmt};

/// Runs both rewrites on `program`.
pub fn run(program: &mut Program) {
    let mut names = Names::default();
    walk_program(&mut names, program);
    let mut top = HashSet::new();
    for s in &program.statements {
        match &s.kind {
            StmtKind::Global(g) => top.extend(g.items.iter().map(|i| i.name.name.clone())),
            StmtKind::Function(f) => {
                top.insert(f.name.name.clone());
            }
            StmtKind::Class(c) => {
                top.insert(c.name.name.clone());
            }
            _ => {}
        }
    }
    let masking = crate::locals::masking(program);
    let mut f = Flatten {
        masking,
        top,
        used: names.0,
        scopes: Vec::new(),
    };
    let mut list = std::mem::take(&mut program.statements);
    f.list(&mut list);
    program.statements = list;
    walk_program(&mut Unparen { keep: None }, program);
    readable_temporaries(program);
}

/// Locals the optimiser made (`__lsxT1_band_3`, `__lsxI2_a`: a letter, a number, the name of
/// what they hold) take that name (`band_3`) where neither their function nor the top level
/// uses it and it is no library function; else they stay.
fn readable_temporaries(program: &mut Program) {
    fn readable(n: &str) -> Option<&str> {
        let rest = n.strip_prefix("__lsx")?;
        let rest = rest.trim_start_matches(|c: char| c.is_ascii_uppercase());
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let name = rest[digits..].strip_prefix('_')?;
        (digits > 0 && name.starts_with(|c: char| c.is_ascii_alphabetic())).then_some(name)
    }
    let library = |n: &str| {
        leekscript_runtime::stdlib::FUNCTIONS
            .iter()
            .any(|f| f.name == n || f.alias == Some(n))
    };
    // Names of the top level (globals, functions, classes, and the main code's).
    let mut top = Names::default();
    for s in &mut program.statements {
        match &mut s.kind {
            StmtKind::Function(f) => top.add(&f.name.name),
            StmtKind::Class(c) => top.add(&c.name.name),
            _ => top.visit_stmt(s),
        }
    }
    let masking = crate::locals::masking(program);
    // Per function or method: its temporaries' new names.
    struct Rename<'a>(&'a HashMap<String, String>);
    impl VisitMut for Rename<'_> {
        fn visit_stmt(&mut self, s: &mut Stmt) {
            if let StmtKind::Var(d) = &mut s.kind {
                for i in &mut d.items {
                    if let Some(n) = self.0.get(&i.name.name) {
                        i.name.name = n.clone();
                    }
                }
            }
            walk_stmt(self, s);
        }
        fn visit_expr(&mut self, e: &mut Expr) {
            if let ExprKind::Ident(n) = &mut e.kind
                && let Some(r) = self.0.get(n.as_str())
            {
                *n = r.clone();
            }
            walk_expr(self, e);
        }
    }
    struct Bodies<'a> {
        top: &'a HashMap<String, usize>,
        avoid: &'a dyn Fn(&str) -> bool,
    }
    impl Bodies<'_> {
        fn body(&mut self, b: &mut Block) {
            let mut used = Names::default();
            walk_block(&mut used, b);
            let mut map = HashMap::new();
            let mut temps: Vec<String> = used
                .0
                .keys()
                .filter(|n| readable(n).is_some())
                .cloned()
                .collect();
            temps.sort();
            let mut taken: HashSet<String> = used.0.into_keys().collect();
            for t in temps {
                // (only the name itself: `a2` for a cached `a` would mislead)
                let n = readable(&t).expect("a temporary").to_string();
                if !taken.contains(&n) && !self.top.contains_key(&n) && !(self.avoid)(&n) {
                    taken.insert(n.clone());
                    map.insert(t, n);
                }
            }
            if !map.is_empty() {
                Rename(&map).visit_block(b);
            }
        }
    }
    impl VisitMut for Bodies<'_> {
        fn visit_stmt(&mut self, s: &mut Stmt) {
            if let StmtKind::Function(f) = &mut s.kind {
                self.body(&mut f.body);
                return;
            }
            walk_stmt(self, s);
        }
        fn visit_member(&mut self, m: &mut ClassMember) {
            match &mut m.kind {
                MemberKind::Method { body, .. } | MemberKind::Constructor { body, .. } => {
                    self.body(body)
                }
                MemberKind::Field { .. } => {}
            }
        }
    }
    let avoid = |n: &str| library(n) || masking.contains(n) || n.starts_with("u_");
    let mut b = Bodies {
        top: &top.0,
        avoid: &avoid,
    };
    walk_program(&mut b, program);
}

/// Occurrences of every name: variables read or declared, parameters, functions, classes,
/// type names.
#[derive(Default)]
pub(crate) struct Names(pub(crate) HashMap<String, usize>);

impl Names {
    pub(crate) fn add(&mut self, n: &str) {
        *self.0.entry(n.to_string()).or_default() += 1;
    }
}

impl VisitMut for Names {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &s.kind {
            StmtKind::Var(d) => d.items.iter().for_each(|i| self.add(&i.name.name)),
            StmtKind::Global(g) => g.items.iter().for_each(|i| self.add(&i.name.name)),
            StmtKind::Function(f) => self.add(&f.name.name),
            StmtKind::Class(c) => self.add(&c.name.name),
            StmtKind::For(f) => self.add(&f.binding.name.name),
            StmtKind::ForIn(f) => {
                self.add(&f.value.name.name);
                if let Some(k) = &f.key {
                    self.add(&k.name.name);
                }
            }
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &e.kind {
            self.add(n);
        }
        walk_expr(self, e);
    }

    fn visit_param(&mut self, p: &mut Param) {
        self.add(&p.name.name);
        walk_param(self, p);
    }

    fn visit_type(&mut self, t: &mut TypeExpr) {
        if let TypeKind::Named(n) = &t.kind {
            self.add(n);
        }
    }
}

struct Flatten {
    /// Names whose declarations stay in their block, and that new names avoid
    /// ([`crate::locals::masking`]).
    masking: HashSet<String>,
    /// Names declared at the top level (globals, functions, classes).
    top: HashSet<String>,
    /// Occurrences of each name in the current function (the whole program outside them):
    /// new names avoid them.
    used: HashMap<String, usize>,
    /// Names declared by the enclosing statement lists, loops and parameters.
    scopes: Vec<HashSet<String>>,
}

/// The statements of a scope block: `{ … }` or `if (true) { … }` without `else`.
fn scope_block(s: &mut Stmt) -> Option<&mut Vec<Stmt>> {
    match &mut s.kind {
        StmtKind::Block(b) => Some(&mut b.statements),
        StmtKind::If(IfStmt {
            cond:
                Expr {
                    kind: ExprKind::Bool(true),
                    ..
                },
            then_body: Body::Block(b),
            else_branch: None,
        }) => Some(&mut b.statements),
        _ => None,
    }
}

/// The variables a block declares at its top level; `None` when it declares something else
/// (a function, class or global) or holds a lambda or a function.
fn declared(list: &mut [Stmt]) -> Option<Vec<String>> {
    struct Nested(bool);
    impl VisitMut for Nested {
        fn visit_stmt(&mut self, s: &mut Stmt) {
            if matches!(
                s.kind,
                StmtKind::Function(_) | StmtKind::Class(_) | StmtKind::Global(_)
            ) {
                self.0 = true;
            }
            walk_stmt(self, s);
        }
        fn visit_expr(&mut self, e: &mut Expr) {
            if matches!(e.kind, ExprKind::Lambda(_) | ExprKind::Function(_)) {
                self.0 = true;
            }
            walk_expr(self, e);
        }
    }
    let mut nested = Nested(false);
    let mut out = Vec::new();
    for s in list.iter_mut() {
        nested.visit_stmt(s);
        if let StmtKind::Var(d) = &s.kind {
            out.extend(d.items.iter().map(|i| i.name.name.clone()));
        }
    }
    (!nested.0).then_some(out)
}

impl Flatten {
    fn list(&mut self, list: &mut Vec<Stmt>) {
        // Inner lists first: a block's own blocks are spliced into it before it is spliced.
        let own: HashSet<String> = list
            .iter()
            .filter_map(|s| match &s.kind {
                StmtKind::Var(d) => Some(d.items.iter().map(|i| i.name.name.clone())),
                _ => None,
            })
            .flatten()
            .collect();
        self.scopes.push(own);
        for s in list.iter_mut() {
            Inner(self).visit_stmt(s);
        }
        self.scopes.pop();
        // A block ending the run (`return`, `break`, `continue` at its top level) is spliced
        // only last: nothing may follow such a statement in a block.
        let last = list.len().saturating_sub(1);
        let mut decls: Vec<Option<Vec<String>>> = Vec::with_capacity(list.len());
        for (k, s) in list.iter_mut().enumerate() {
            let masking = &self.masking;
            decls.push(scope_block(s).and_then(|b| {
                let jumps = b.iter().any(|x| {
                    matches!(
                        x.kind,
                        StmtKind::Return(_) | StmtKind::Break | StmtKind::Continue
                    )
                });
                if jumps && k != last {
                    None
                } else {
                    declared(b).filter(|d| !d.iter().any(|n| masking.contains(n)))
                }
            }));
        }
        if decls.iter().all(Option::is_none) {
            return;
        }
        // Per name: occurrences in the whole list, and inside the sibling blocks declaring it.
        let mut all = Names::default();
        list.iter_mut().for_each(|s| all.visit_stmt(s));
        let mut inside: HashMap<String, usize> = HashMap::new();
        for (s, d) in list.iter_mut().zip(&decls) {
            let Some(d) = d else { continue };
            let mut n = Names::default();
            for x in scope_block(s).into_iter().flatten() {
                n.visit_stmt(x);
            }
            for name in d {
                *inside.entry(name.clone()).or_default() += n.0.get(name).copied().unwrap_or(0);
            }
        }
        let mut kept: HashSet<String> = HashSet::new();
        let mut out = Vec::with_capacity(list.len());
        for (mut s, d) in std::mem::take(list).into_iter().zip(decls) {
            let Some(d) = d else {
                out.push(s);
                continue;
            };
            let mut renames: HashMap<String, String> = HashMap::new();
            for name in d {
                if renames.contains_key(&name) {
                    continue;
                }
                let free = all.0.get(&name).copied().unwrap_or(0) == inside[&name]
                    && !self.top.contains(&name)
                    && !self.scopes.iter().any(|sc| sc.contains(&name));
                if free && kept.insert(name.clone()) {
                    continue;
                }
                let fresh = (2..)
                    .map(|k| format!("{name}{k}"))
                    .find(|c| {
                        !self.used.contains_key(c)
                            && !self.top.contains(c)
                            && !self.masking.contains(c)
                    })
                    .expect("a free name");
                self.used.insert(fresh.clone(), 1);
                renames.insert(name, fresh);
            }
            let body = scope_block(&mut s).expect("a scope block");
            if !renames.is_empty() {
                let mut r = Rename(&renames);
                body.iter_mut().for_each(|x| r.visit_stmt(x));
            }
            out.append(body);
        }
        *list = out;
    }
}

/// Visits the statement lists below a statement, with the scopes it opens.
struct Inner<'a>(&'a mut Flatten);

impl VisitMut for Inner<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        let mut opened = HashSet::new();
        let mut used = None;
        match &mut s.kind {
            StmtKind::Function(f) => {
                let mut n = Names::default();
                walk_block(&mut n, &mut f.body);
                f.params.iter().for_each(|p| n.add(&p.name.name));
                used = Some(std::mem::replace(&mut self.0.used, n.0));
                opened.extend(f.params.iter().map(|p| p.name.name.clone()));
            }
            StmtKind::For(f) => {
                opened.insert(f.binding.name.name.clone());
            }
            StmtKind::ForIn(f) => {
                opened.insert(f.value.name.name.clone());
                if let Some(k) = &f.key {
                    opened.insert(k.name.name.clone());
                }
            }
            _ => {}
        }
        self.0.scopes.push(opened);
        walk_stmt(self, s);
        self.0.scopes.pop();
        if let Some(u) = used {
            self.0.used = u;
        }
    }

    fn visit_block(&mut self, b: &mut Block) {
        self.0.list(&mut b.statements);
    }

    fn visit_body(&mut self, b: &mut Body) {
        match b {
            Body::Block(block) => self.0.list(&mut block.statements),
            Body::Single(s) => self.visit_stmt(s),
            Body::Empty(_) => {}
        }
    }
}

struct Rename<'a>(&'a HashMap<String, String>);

impl Rename<'_> {
    fn ident(&self, i: &mut Ident) {
        if let Some(n) = self.0.get(&i.name) {
            i.name = n.clone();
        }
    }
}

impl VisitMut for Rename<'_> {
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
        if let ExprKind::Ident(n) = &mut e.kind
            && let Some(new) = self.0.get(n.as_str())
        {
            *n = new.clone();
        }
        walk_expr(self, e);
    }
}

/// Removes parentheses around atoms.
struct Unparen {
    /// A parenthesised number that is the target of `.`, `[` or `(` (`(1).x`): kept.
    keep: Option<*const Expr>,
}

/// An expression the printer never needs to parenthesise as an operand: a name, a
/// non-negative literal, `a[k]` on a name.
fn atom(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Ident(_) | ExprKind::Bool(_) | ExprKind::Null | ExprKind::String(_) => true,
        ExprKind::Number(n) => !n.negative && !n.raw.starts_with('-'),
        ExprKind::Index { target, index, .. } => {
            matches!(target.kind, ExprKind::Ident(_)) && atom(index)
        }
        _ => false,
    }
}

impl VisitMut for Unparen {
    fn visit_expr(&mut self, e: &mut Expr) {
        let target = match &e.kind {
            ExprKind::Member { object, .. } => Some(&**object),
            ExprKind::Index { target, .. } => Some(&**target),
            ExprKind::Call { callee, .. } => Some(&**callee),
            _ => None,
        };
        let outer = self.keep;
        self.keep = target
            .filter(
                |t| matches!(&t.kind, ExprKind::Paren(x) if matches!(x.kind, ExprKind::Number(_))),
            )
            .map(|t| t as *const Expr);
        let kept = outer == Some(e as *const Expr);
        walk_expr(self, e);
        self.keep = outer;
        if kept {
            return;
        }
        if let ExprKind::Paren(x) = &e.kind
            && atom(x)
        {
            *e = (**x).clone();
        }
    }
}
