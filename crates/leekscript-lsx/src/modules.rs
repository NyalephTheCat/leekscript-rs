//! Modules: `import` / `export` bundled into one file.
//!
//! An lsx file may `import { a, b as c } from "m"` or `import * as M from "m"` (`M.a`), and
//! mark its declarations `export` (`export { a } from "m"` re-exports). The module's statements
//! are bundled once, at its first import (like an `include`); importing a name it does not
//! export is an error. Each file keeps its names: a top-level name declared by several files
//! keeps its spelling in the first (the root, then in loading order) and is renamed
//! (`<file>_<name>`) in the others, with every reference in that file not shadowed by a local
//! of the same name. A module's top-level `var` becomes a `global` (module state: set once,
//! seen by its functions).

use std::collections::{HashMap, HashSet};

use leekscript_syntax::ast::*;
use leekscript_syntax::{SourceMap, Span};

use crate::compile::Error;
use crate::visit::*;

/// Bundles the modules of `program` (files of `sources`). Each imported name goes to `links`
/// with the declaration it names (for an editor).
pub fn run(
    program: &mut Program,
    sources: &SourceMap,
    links: &mut Vec<(Span, Span)>,
) -> Vec<Error> {
    let mut errors = Vec::new();
    let modular = program
        .statements
        .iter()
        .any(|s| matches!(s.kind, StmtKind::Import(_) | StmtKind::Export(_)));
    if !modular {
        return errors;
    }
    let file_of = |s: &Stmt| sources.file_at(s.span.start as usize);
    let nfiles = sources.files().len();
    // Unwrap `export` declarations; module `var`s become globals.
    let mut exports: Vec<HashSet<String>> = vec![HashSet::new(); nfiles];
    // Re-exports: (file, name, module).
    let mut reexports: Vec<(usize, Ident, usize)> = Vec::new();
    let mut statements = Vec::with_capacity(program.statements.len());
    for s in std::mem::take(&mut program.statements) {
        let f = file_of(&s);
        let s = match s.kind {
            StmtKind::Export(ExportDecl::Decl(d)) => {
                exports[f].extend(declared(&d));
                *d
            }
            StmtKind::Export(ExportDecl::From {
                names, path_span, ..
            }) => {
                match sources.link(path_span.start) {
                    Some(m) => reexports.extend(names.into_iter().map(|n| (f, n, m))),
                    None => errors.push(Error::new("unknown module", path_span)),
                }
                continue;
            }
            _ => s,
        };
        let s = match s.kind {
            StmtKind::Var(d) if f != 0 => Stmt {
                kind: StmtKind::Global(GlobalDecl {
                    annotations: d.annotations,
                    ty: match d.kind {
                        DeclKind::Typed(t) => Some(t),
                        DeclKind::Var(_) => None,
                    },
                    items: d.items,
                }),
                span: s.span,
            },
            kind => Stmt { kind, span: s.span },
        };
        statements.push(s);
    }
    program.statements = statements;
    // Top-level names by file, and their names in the bundle.
    let mut declared_in: Vec<Vec<String>> = vec![Vec::new(); nfiles];
    // (file, name) → span of the declared name (payload enums' variants too).
    let mut decl_spans: HashMap<(usize, String), Span> = HashMap::new();
    for s in &program.statements {
        let f = file_of(s);
        declared_in[f].extend(declared(s));
        for id in declared_idents(s) {
            decl_spans.entry((f, id.name.clone())).or_insert(id.span);
        }
    }
    let taken: HashSet<String> = crate::scalars::words(program);
    let mut owner: HashMap<String, usize> = HashMap::new();
    let mut bundle: Vec<HashMap<String, String>> = vec![HashMap::new(); nfiles];
    let mut used = taken.clone();
    for (f, names) in declared_in.iter().enumerate() {
        for n in names {
            let first = *owner.entry(n.clone()).or_insert(f);
            let name = if first == f {
                n.clone()
            } else {
                let stem = stem(&sources.files()[f].name);
                let mut k = format!("{stem}_{n}");
                while used.contains(&k) {
                    k.push('_');
                }
                used.insert(k.clone());
                k
            };
            bundle[f].insert(n.clone(), name);
        }
    }
    // Exported names, re-exports followed.
    let exported = |m: usize, n: &str| -> Option<String> {
        let mut m = m;
        for _ in 0..nfiles + 1 {
            if exports[m].contains(n) {
                return bundle[m].get(n).cloned();
            }
            match reexports.iter().find(|(f, x, _)| *f == m && x.name == n) {
                Some((_, _, next)) => m = *next,
                None => return None,
            }
        }
        None
    };
    // The declaration an exported name stands for, re-exports followed.
    let exported_decl = |m: usize, n: &str| -> Option<Span> {
        let mut m = m;
        for _ in 0..nfiles + 1 {
            if let Some(s) = decl_spans.get(&(m, n.to_string())) {
                return Some(*s);
            }
            match reexports.iter().find(|(f, x, _)| *f == m && x.name == n) {
                Some((_, _, next)) => m = *next,
                None => return None,
            }
        }
        None
    };
    // The variants of each file's exported payload enums (imported by their bare name).
    let mut variants: Vec<HashSet<String>> = vec![HashSet::new(); nfiles];
    for s in &program.statements {
        if let StmtKind::Class(c) = &s.kind
            && let Some(consts) = &c.enum_constants
            && consts.iter().any(|k| k.fields.is_some())
        {
            let f = file_of(s);
            if exports[f].contains(&c.name.name) {
                variants[f].extend(consts.iter().map(|k| k.name.name.clone()));
            }
        }
    }
    // Each file's view: its names, its imports, its namespaces.
    let mut views: Vec<View> = (0..nfiles)
        .map(|f| View {
            names: bundle[f].clone(),
            namespaces: HashMap::new(),
        })
        .collect();
    for s in &program.statements {
        let StmtKind::Import(i) = &s.kind else {
            continue;
        };
        let f = file_of(s);
        let Some(m) = sources.link(i.path_span.start) else {
            errors.push(Error::new("unknown module", i.path_span));
            continue;
        };
        match &i.kind {
            ImportKind::Named(names) => {
                for (n, alias) in names {
                    if let Some(d) = exported_decl(m, &n.name) {
                        links.push((n.span, d));
                    }
                    match exported(m, &n.name) {
                        Some(target) => {
                            let local = alias.as_ref().unwrap_or(n).name.clone();
                            views[f].names.insert(local, target);
                        }
                        None if variants[m].contains(&n.name) => {
                            let local = alias.as_ref().unwrap_or(n).name.clone();
                            views[f].names.insert(local, n.name.clone());
                        }
                        None => errors.push(Error::new(
                            format!("`{}` is not exported by \"{}\"", n.name, i.path.value),
                            n.span,
                        )),
                    }
                }
            }
            ImportKind::Namespace(ns) => {
                let mut members = HashMap::new();
                for n in declared_in[m]
                    .iter()
                    .chain(reexports.iter().filter(|r| r.0 == m).map(|r| &r.1.name))
                {
                    if let Some(t) = exported(m, n) {
                        members.insert(n.clone(), t);
                    }
                }
                views[f].namespaces.insert(ns.name.clone(), members);
            }
        }
    }
    if !errors.is_empty() {
        return errors;
    }
    program
        .statements
        .retain(|s| !matches!(s.kind, StmtKind::Import(_)));
    for s in &mut program.statements {
        let f = file_of(s);
        let mut r = Rename {
            view: &views[f],
            scopes: Vec::new(),
            errors: &mut errors,
        };
        r.visit_stmt(s);
    }
    errors
}

/// A file name's stem, as an identifier part.
fn stem(name: &str) -> String {
    let base = name.rsplit('/').next().unwrap_or(name);
    let base = base.split('.').next().unwrap_or(base);
    let s: String = base
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect();
    if s.is_empty() { "m".into() } else { s }
}

/// The names a top-level statement declares, as written (with a payload enum's variants).
fn declared_idents(s: &Stmt) -> Vec<&Ident> {
    match &s.kind {
        StmtKind::Function(f) => vec![&f.name],
        StmtKind::Class(c) => std::iter::once(&c.name)
            .chain(c.enum_constants.iter().flatten().map(|k| &k.name))
            .collect(),
        StmtKind::Global(g) => g.items.iter().map(|i| &i.name).collect(),
        StmtKind::Var(v) => v.items.iter().map(|i| &i.name).collect(),
        _ => Vec::new(),
    }
}

/// The top-level names a statement declares.
fn declared(s: &Stmt) -> Vec<String> {
    match &s.kind {
        StmtKind::Function(f) => vec![f.name.name.clone()],
        StmtKind::Class(c) => vec![c.name.name.clone()],
        StmtKind::Global(g) => g.items.iter().map(|i| i.name.name.clone()).collect(),
        StmtKind::Var(v) => v.items.iter().map(|i| i.name.name.clone()).collect(),
        _ => Vec::new(),
    }
}

struct View {
    /// Top-level name (own or imported) → name in the bundle.
    names: HashMap<String, String>,
    /// `import * as Ns`: Ns → (exported name → name in the bundle).
    namespaces: HashMap<String, HashMap<String, String>>,
}

/// Renames one file's references to the names of the bundle.
struct Rename<'a> {
    view: &'a View,
    /// Local scopes (innermost last); empty at top level.
    scopes: Vec<HashSet<String>>,
    errors: &'a mut Vec<Error>,
}

impl Rename<'_> {
    fn local(&self, n: &str) -> bool {
        self.scopes.iter().any(|s| s.contains(n))
    }

    fn declare(&mut self, n: &str) {
        if let Some(s) = self.scopes.last_mut() {
            s.insert(n.to_string());
        }
    }

    /// A declaration's name: renamed at top level.
    fn name(&self, id: &mut Ident) {
        if self.scopes.is_empty()
            && let Some(n) = self.view.names.get(&id.name)
        {
            id.name = n.clone();
        }
    }

    fn scoped<F: FnOnce(&mut Self)>(&mut self, names: Vec<String>, f: F) {
        self.scopes.push(names.into_iter().collect());
        f(self);
        self.scopes.pop();
    }

    fn params(&mut self, params: &mut [Param], body: &mut Block) {
        for p in params.iter_mut() {
            if let Some(d) = &mut p.default {
                self.visit_expr(d);
            }
            if let Some(t) = &mut p.ty {
                self.visit_type(t);
            }
        }
        let names = params.iter().map(|p| p.name.name.clone()).collect();
        self.scoped(names, |r| walk_block(r, body));
    }
}

impl VisitMut for Rename<'_> {
    fn visit_block(&mut self, b: &mut Block) {
        self.scoped(Vec::new(), |r| walk_block(r, b));
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &mut s.kind {
            StmtKind::Var(d) => {
                if let DeclKind::Typed(t) = &mut d.kind {
                    self.visit_type(t);
                }
                for i in &mut d.items {
                    if let Some(e) = &mut i.init {
                        self.visit_expr(e);
                    }
                    self.name(&mut i.name);
                    self.declare(&i.name.name.clone());
                }
            }
            StmtKind::Global(g) => {
                if let Some(t) = &mut g.ty {
                    self.visit_type(t);
                }
                for i in &mut g.items {
                    if let Some(e) = &mut i.init {
                        self.visit_expr(e);
                    }
                    self.name(&mut i.name);
                }
            }
            StmtKind::Function(f) => {
                self.name(&mut f.name);
                self.declare(&f.name.name.clone());
                if let Some(ReturnSpec::Type(ty) | ReturnSpec::Guard { ty, .. }) = &mut f.ret {
                    self.visit_type(ty);
                }
                self.params(&mut f.params, &mut f.body);
            }
            StmtKind::Class(c) => {
                self.name(&mut c.name);
                if let Some(p) = &mut c.extends
                    && !self.local(&p.name)
                    && let Some(n) = self.view.names.get(&p.name)
                {
                    p.name = n.clone();
                }
                // Members are looked up before outer names.
                let members = c
                    .members
                    .iter()
                    .filter_map(|m| match &m.kind {
                        MemberKind::Field { name, .. } | MemberKind::Method { name, .. } => {
                            Some(name.name.clone())
                        }
                        MemberKind::Constructor { .. } => None,
                    })
                    .collect();
                self.scoped(members, |r| {
                    for m in &mut c.members {
                        r.visit_member(m);
                    }
                });
            }
            StmtKind::For(f) => {
                let name =
                    (!matches!(f.binding.decl, ForDecl::None)).then(|| f.binding.name.name.clone());
                if name.is_none()
                    && !self.local(&f.binding.name.name)
                    && let Some(n) = self.view.names.get(&f.binding.name.name)
                {
                    f.binding.name.name = n.clone();
                }
                self.scoped(name.into_iter().collect(), |r| walk_stmt(r, s));
            }
            StmtKind::ForIn(f) => {
                self.visit_expr(&mut f.iterable);
                let names = f
                    .key
                    .iter()
                    .chain(std::iter::once(&f.value))
                    .map(|b| b.name.name.clone())
                    .collect();
                self.scoped(names, |r| r.visit_body(&mut f.body));
            }
            _ => walk_stmt(self, s),
        }
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        match &mut m.kind {
            MemberKind::Method { params, body, .. } | MemberKind::Constructor { params, body } => {
                self.params(params, body);
            }
            _ => walk_member(self, m),
        }
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        match &mut e.kind {
            ExprKind::Ident(n) => {
                if !self.local(n)
                    && let Some(t) = self.view.names.get(n.as_str())
                {
                    *n = t.clone();
                }
                return;
            }
            ExprKind::Member { object, name, .. } => {
                if let ExprKind::Ident(ns) = &object.kind
                    && !self.local(ns)
                    && let Some(members) = self.view.namespaces.get(ns)
                {
                    match members.get(&name.name) {
                        Some(t) => {
                            // (located at the member's name: what the editor shows)
                            let at = name.span;
                            e.kind = ExprKind::Ident(t.clone());
                            e.span = at;
                        }
                        None => self.errors.push(Error::new(
                            format!("`{}` is not exported by the module {ns}", name.name),
                            name.span,
                        )),
                    }
                    return;
                }
            }
            ExprKind::Function(f) => {
                let (params, body) = (&mut f.params, &mut f.body);
                self.params(params, body);
                return;
            }
            ExprKind::Lambda(l) => {
                let names = l.params.iter().map(|p| p.name.name.clone()).collect();
                self.scoped(names, |r| walk_expr(r, e));
                return;
            }
            _ => {}
        }
        walk_expr(self, e);
    }

    fn visit_type(&mut self, t: &mut TypeExpr) {
        match &mut t.kind {
            TypeKind::Named(n) => {
                if let Some(x) = self.view.names.get(n.as_str()) {
                    *n = x.clone();
                }
            }
            TypeKind::Generic { name, args } => {
                if let Some(x) = self.view.names.get(name.as_str()) {
                    *name = x.clone();
                }
                args.iter_mut().for_each(|a| self.visit_type(a));
            }
            TypeKind::Null => {}
            TypeKind::Array(x) | TypeKind::Set(x) => {
                if let Some(x) = x {
                    self.visit_type(x);
                }
            }
            TypeKind::Map(kv) => {
                if let Some((k, v)) = kv {
                    self.visit_type(k);
                    self.visit_type(v);
                }
            }
            TypeKind::Function { params, ret, .. } => {
                params.iter_mut().for_each(|p| self.visit_type(p));
                if let Some(r) = ret {
                    self.visit_type(r);
                }
            }
            TypeKind::Nullable(x) => self.visit_type(x),
            TypeKind::Union(ts) => ts.iter_mut().for_each(|t| self.visit_type(t)),
        }
    }
}
