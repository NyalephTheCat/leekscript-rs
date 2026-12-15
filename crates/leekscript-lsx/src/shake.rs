//! Tree shaking: declarations the program never refers to are removed.
//!
//! The outputs are bundles (every included file, libraries whole) and the server bounds their
//! size (JVM limits per method and class). Removed:
//! - top-level functions, classes and globals not reachable from the top-level code (and the
//!   host's hooks, `beforeFight` and `afterFight`): a
//!   declaration is reachable when a reachable part of the program names it (an identifier, a
//!   member name, a type, or a string literal: `o["m"](…)` looks a method up by name). A global
//!   is a root when its initialiser may have an effect (a call, a construction);
//! - methods of kept classes whose name nothing reachable mentions, except those the language
//!   calls implicitly (`string`, `equals`, `hash`, `compare`, constructors).
//!
//! Fields stay (string conversion, JSON and `clone` show them), except the unread tables of
//! the `@comptime` class; methods stay when the program
//! lists them (`C.methods`, `C.staticMethods`); nothing is removed from a program that calls
//! `getUsedRAM` (the removed values would not be counted). Names are compared without
//! scopes, so a local named like a function keeps the function: removal is conservative.

use std::collections::HashSet;

use leekscript_syntax::ast::*;

use crate::visit::*;

/// Top-level functions the Leek Wars host calls by name (`leekwars-generator`, `run_hook`).
const HOOKS: &[&str] = &["beforeFight", "afterFight"];

/// Methods called by the language itself.
const IMPLICIT: &[&str] = &["string", "equals", "hash", "compare", "constructor"];

/// Class reflection: the lists of a class's methods.
const REFLECTION: &[&str] = &["methods", "staticMethods"];

/// Whether removing unused declarations would be observable: the program measures its RAM.
pub(crate) fn measures_ram(program: &mut Program) -> bool {
    names_in(|v| walk_program(v, program)).contains("getUsedRAM")
}

/// Removes what nothing reachable names; returns the number of declarations removed.
pub fn run(program: &mut Program) -> usize {
    if measures_ram(program) {
        return 0;
    }
    let mut removed = 0;
    loop {
        let n = top_level(program) + methods(program);
        if n == 0 {
            return removed;
        }
        removed += n;
    }
}

/// The names `x` mentions.
fn names_in<F: FnOnce(&mut Names)>(f: F) -> HashSet<String> {
    let mut n = Names(HashSet::new());
    f(&mut n);
    n.0
}

struct Names(HashSet<String>);

impl VisitMut for Names {
    fn visit_expr(&mut self, e: &mut Expr) {
        match &e.kind {
            ExprKind::Ident(n) => {
                self.0.insert(n.clone());
            }
            ExprKind::Member { name, .. } => {
                self.0.insert(name.name.clone());
            }
            ExprKind::String(s) => {
                self.0.insert(s.value.clone());
            }
            _ => {}
        }
        walk_expr(self, e);
    }

    fn visit_type(&mut self, t: &mut TypeExpr) {
        type_names(t, &mut self.0);
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Class(c) = &s.kind
            && let Some(p) = &c.extends
        {
            self.0.insert(p.name.clone());
        }
        walk_stmt(self, s);
    }
}

/// The class names a type mentions.
pub(crate) fn type_names(t: &TypeExpr, out: &mut HashSet<String>) {
    match &t.kind {
        TypeKind::Named(n) => {
            out.insert(n.clone());
        }
        TypeKind::Null => {}
        TypeKind::Array(x) | TypeKind::Set(x) => {
            if let Some(x) = x {
                type_names(x, out);
            }
        }
        TypeKind::Map(kv) => {
            if let Some((k, v)) = kv {
                type_names(k, out);
                type_names(v, out);
            }
        }
        TypeKind::Function { params, ret, .. } => {
            params.iter().for_each(|p| type_names(p, out));
            if let Some(r) = ret {
                type_names(r, out);
            }
        }
        TypeKind::Generic { name, args } => {
            out.insert(name.clone());
            args.iter().for_each(|a| type_names(a, out));
        }
        TypeKind::Nullable(x) => type_names(x, out),
        TypeKind::Union(ts) => ts.iter().for_each(|t| type_names(t, out)),
    }
}

/// The functions and classes of `stmts` that `roots` reach by name (transitively), in order.
pub(crate) fn reached(stmts: &[Stmt], roots: HashSet<String>) -> Vec<Stmt> {
    reached_with(stmts, roots, false)
}

/// [`reached`], the globals reached too when `globals`.
pub(crate) fn reached_with(stmts: &[Stmt], mut roots: HashSet<String>, globals: bool) -> Vec<Stmt> {
    let decls: Vec<(Vec<String>, HashSet<String>)> = stmts
        .iter()
        .map(|s| {
            let named = matches!(s.kind, StmtKind::Function(_) | StmtKind::Class(_))
                || (globals && matches!(s.kind, StmtKind::Global(_)));
            let names = names_in(|n| n.visit_stmt(&mut s.clone()));
            (if named { declared(s) } else { Vec::new() }, names)
        })
        .collect();
    let mut keep = vec![false; stmts.len()];
    loop {
        let mut changed = false;
        for (i, (d, names)) in decls.iter().enumerate() {
            if !keep[i] && d.iter().any(|x| roots.contains(x)) {
                keep[i] = true;
                roots.extend(names.iter().cloned());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    stmts
        .iter()
        .zip(keep)
        .filter(|(_, k)| *k)
        .map(|(s, _)| s.clone())
        .collect()
}

/// The names `e` mentions.
pub(crate) fn expr_names(e: &Expr) -> HashSet<String> {
    names_in(|n| n.visit_expr(&mut e.clone()))
}

/// The names a top-level statement declares (empty for code).
fn declared(s: &Stmt) -> Vec<String> {
    match &s.kind {
        StmtKind::Function(f) => vec![f.name.name.clone()],
        StmtKind::Class(c) => vec![c.name.name.clone()],
        StmtKind::Global(g) => g.items.iter().map(|i| i.name.name.clone()).collect(),
        _ => Vec::new(),
    }
}

/// Whether evaluating `e` can have no effect (and no error).
pub(crate) fn pure(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::Null
        | ExprKind::Ident(_)
        | ExprKind::Function(_)
        | ExprKind::Lambda(_) => true,
        ExprKind::Paren(x) => pure(x),
        ExprKind::Array(items) => items.iter().all(pure),
        ExprKind::Map(entries) => entries.iter().all(|m| pure(&m.key) && pure(&m.value)),
        _ => false,
    }
}

fn top_level(program: &mut Program) -> usize {
    let n = program.statements.len();
    let decls: Vec<Vec<String>> = program.statements.iter().map(declared).collect();
    let roots: Vec<bool> = program
        .statements
        .iter()
        .map(|s| match &s.kind {
            StmtKind::Function(f) => HOOKS.contains(&f.name.name.as_str()),
            StmtKind::Class(_) => false,
            StmtKind::Global(g) => g
                .items
                .iter()
                .any(|i| i.init.as_ref().is_some_and(|e| !pure(e))),
            _ => true,
        })
        .collect();
    let refs: Vec<HashSet<String>> = program
        .statements
        .iter_mut()
        .map(|s| names_in(|v| v.visit_stmt(s)))
        .collect();
    let mut live: Vec<bool> = roots.clone();
    let mut names: HashSet<String> = HashSet::new();
    let mut work: Vec<usize> = (0..n).filter(|&i| live[i]).collect();
    while let Some(i) = work.pop() {
        for r in &refs[i] {
            if names.insert(r.clone()) {
                for j in 0..n {
                    if !live[j] && decls[j].iter().any(|d| d == r) {
                        live[j] = true;
                        work.push(j);
                    }
                }
            }
        }
    }
    let mut i = 0;
    let before = program.statements.len();
    program.statements.retain(|_| {
        let keep = live[i];
        i += 1;
        keep
    });
    before - program.statements.len()
}

fn methods(program: &mut Program) -> usize {
    let names = names_in(|v| walk_program(v, program));
    if REFLECTION.iter().any(|r| names.contains(*r)) {
        return 0;
    }
    let mut removed = 0;
    for s in &mut program.statements {
        let StmtKind::Class(c) = &mut s.kind else {
            continue;
        };
        let before = c.members.len();
        // The @comptime tables are never instances: their unread fields go too.
        let tables = c.name.name == crate::comptime::CLASS;
        c.members.retain(|m| match &m.kind {
            MemberKind::Method { name, .. } => {
                IMPLICIT.contains(&name.name.as_str()) || names.contains(&name.name)
            }
            MemberKind::Field { name, .. } if tables => names.contains(&name.name),
            _ => true,
        });
        removed += before - c.members.len();
    }
    removed
}
