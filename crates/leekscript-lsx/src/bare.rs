//! Bare members over top-level names.
//!
//! Inside a class, LeekScript resolves a bare name to a top-level function, class or global
//! before the class's own members (a field `cells` reads the function `cells` when there is
//! one). In lsx, the modules are bundled into one program, so a name a module never imported
//! could capture its members. Inside a class, a bare name that is one of its members (fields,
//! and methods called with a matching number of arguments; its parents' too) and not a local
//! is that member: when a top-level name would capture it, it is written `this.name`
//! (`Class.name` for a static member). Nothing else changes.

use std::collections::{HashMap, HashSet};

use leekscript_syntax::ast::*;
use leekscript_syntax::span::Span;

use crate::lower::{Members, add_member, locals_of, member_shadows};
use crate::visit::{VisitMut, walk_expr, walk_member, walk_program, walk_stmt};

/// A class's own members, (static, instance), and its parent.
struct Class {
    statics: Members,
    instance: Members,
    parent: Option<String>,
}

/// Writes `this.name` / `Class.name` for the bare members a top-level name would capture.
pub fn run(program: &mut Program) {
    let mut top = HashSet::new();
    let mut classes: HashMap<String, Class> = HashMap::new();
    for s in &program.statements {
        match &s.kind {
            StmtKind::Function(f) => {
                top.insert(f.name.name.clone());
            }
            StmtKind::Class(c) => {
                top.insert(c.name.name.clone());
                let (mut statics, mut instance) = (Members::new(), Members::new());
                for m in &c.members {
                    if m.static_span.is_some() {
                        add_member(&mut statics, &m.kind);
                    } else {
                        add_member(&mut instance, &m.kind);
                    }
                }
                classes.insert(
                    c.name.name.clone(),
                    Class {
                        statics,
                        instance,
                        parent: c.extends.as_ref().map(|p| p.name.clone()),
                    },
                );
            }
            StmtKind::Global(g) => top.extend(g.items.iter().map(|i| i.name.name.clone())),
            StmtKind::Var(v) => top.extend(v.items.iter().map(|i| i.name.name.clone())),
            _ => {}
        }
    }
    let mut q = Qualify {
        top,
        classes,
        class: Vec::new(),
        scopes: Vec::new(),
        visible: Vec::new(),
    };
    walk_program(&mut q, program);
}

struct Qualify {
    top: HashSet<String>,
    classes: HashMap<String, Class>,
    /// The classes being visited.
    class: Vec<String>,
    /// Locals in scope (members' and nested functions').
    scopes: Vec<HashSet<String>>,
    /// In the member being visited: its class's (and parents') static and, in an instance
    /// member, instance members.
    visible: Vec<(Members, Members)>,
}

impl Qualify {
    fn local(&self, name: &str) -> bool {
        self.scopes.iter().any(|s| s.contains(name))
    }

    /// The members visible in a member of `class` (static only in a static member), the
    /// nearest class first: a child's member hides its parent's.
    fn members(&self, class: &str, instance: bool) -> (Members, Members) {
        let (mut statics, mut inst) = (Members::new(), Members::new());
        let mut at = Some(class.to_string());
        let mut seen = HashSet::new();
        while let Some(c) = at {
            if !seen.insert(c.clone()) {
                break;
            }
            let Some(k) = self.classes.get(&c) else {
                break;
            };
            for (n, v) in &k.statics {
                statics.entry(n.clone()).or_insert_with(|| v.clone());
            }
            if instance {
                for (n, v) in &k.instance {
                    inst.entry(n.clone()).or_insert_with(|| v.clone());
                }
            }
            at = k.parent.clone();
        }
        (statics, inst)
    }

    /// What a bare `name` (called with `args` arguments, or read: None) is written as, when it
    /// is a member a top-level name would capture.
    fn receiver(&self, name: &str, args: Option<usize>, span: Span) -> Option<Expr> {
        if !self.top.contains(name) || self.local(name) {
            return None;
        }
        let (statics, inst) = self.visible.last()?;
        let is = |m: &Members| match args {
            // Calls: methods of a matching arity (a field holding a function is left alone).
            Some(n) => matches!(m.get(name), Some(Some(_))) && member_shadows(m, name, n),
            None => matches!(m.get(name), Some(None)),
        };
        if is(inst) {
            return Some(Expr {
                kind: ExprKind::This,
                span,
            });
        }
        if is(statics) {
            return Some(Expr {
                kind: ExprKind::Ident(self.class.last()?.clone()),
                span,
            });
        }
        None
    }
}

fn member(object: Expr, name: &str, span: Span) -> ExprKind {
    let mut object = object;
    object.span = span;
    ExprKind::Member {
        object: Box::new(object),
        name: Ident {
            name: name.to_string(),
            span,
        },
        optional: false,
    }
}

impl VisitMut for Qualify {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &mut s.kind {
            StmtKind::Class(c) => {
                self.class.push(c.name.name.clone());
                walk_stmt(self, s);
                self.class.pop();
            }
            StmtKind::Function(f) => {
                let scope = locals_of(&mut f.params, &mut f.body);
                self.scopes.push(scope);
                walk_stmt(self, s);
                self.scopes.pop();
            }
            _ => walk_stmt(self, s),
        }
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        let Some(class) = self.class.last().cloned() else {
            walk_member(self, m);
            return;
        };
        let scope = match &mut m.kind {
            MemberKind::Method { params, body, .. } | MemberKind::Constructor { params, body } => {
                locals_of(params, body)
            }
            MemberKind::Field { .. } => HashSet::new(),
        };
        let visible = self.members(&class, m.static_span.is_none());
        self.scopes.push(scope);
        self.visible.push(visible);
        walk_member(self, m);
        self.visible.pop();
        self.scopes.pop();
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if self.visible.is_empty() {
            walk_expr(self, e);
            return;
        }
        let span = e.span;
        match &mut e.kind {
            ExprKind::Ident(name) => {
                if let Some(object) = self.receiver(name, None, span) {
                    let name = name.clone();
                    e.kind = member(object, &name, span);
                }
                return;
            }
            ExprKind::Call { callee, args } => {
                // A bare callee is a method or left alone (never read as a field).
                if let ExprKind::Ident(name) = &callee.kind {
                    let cspan = callee.span;
                    if let Some(object) = self.receiver(name, Some(args.len()), cspan) {
                        let name = name.clone();
                        callee.kind = member(object, &name, cspan);
                    }
                    for a in args.iter_mut() {
                        self.visit_expr(a);
                    }
                    return;
                }
            }
            ExprKind::Function(f) => {
                let scope = locals_of(&mut f.params, &mut f.body);
                self.scopes.push(scope);
                walk_expr(self, e);
                self.scopes.pop();
                return;
            }
            _ => {}
        }
        walk_expr(self, e);
    }
}
