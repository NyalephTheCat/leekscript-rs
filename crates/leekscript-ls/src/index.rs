//! The symbol index of an analysed program: every name occurrence with the symbol it
//! designates, declarations, local scopes and class ranges.
//!
//! Built once after the analysis (whose tables are keyed by node addresses), it only holds
//! spans, so it outlives nothing.

use std::collections::HashMap;

use leekscript_analysis::{
    Analysis, Binding, ClassId, ClassRef, FuncId, GlobalId, Type, VarId, VarKind,
};
use leekscript_syntax::Span;
use leekscript_syntax::ast::*;

use crate::doxygen::Doc;

/// What a name designates.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Sym {
    /// A local variable or parameter.
    Local(VarId),
    /// A global.
    Global(GlobalId),
    /// A named user function (all its overloads).
    Function(String),
    /// A user class.
    Class(ClassId),
    /// A member (field, method, static or not) of a user class, keyed by its declaring class.
    Member(ClassId, String),
    /// A built-in class (`Array`, `Math`, …).
    BuiltinClass(String),
    /// A library or host function.
    System(String),
    /// A language or host constant.
    Constant(String),
    /// An lsx build-time constant (`@define global NAME = literal`), by name in the bundle:
    /// its reads are replaced by its value, so the analysis does not see it.
    Define(String),
}

impl Sym {
    /// The symbol's name in the analysed program.
    pub fn name<'a>(&'a self, a: &'a Analysis) -> &'a str {
        match self {
            Sym::Local(v) => &a.vars[*v].name,
            Sym::Global(g) => &a.globals[*g].name,
            Sym::Class(c) => &a.classes[*c].name,
            Sym::Function(n)
            | Sym::Member(_, n)
            | Sym::BuiltinClass(n)
            | Sym::System(n)
            | Sym::Constant(n)
            | Sym::Define(n) => n,
        }
    }

    /// Whether the symbol is declared in the program (renamable, has a definition).
    pub fn is_user(&self) -> bool {
        matches!(
            self,
            Sym::Local(_)
                | Sym::Global(_)
                | Sym::Function(_)
                | Sym::Class(_)
                | Sym::Member(..)
                | Sym::Define(_)
        )
    }
}

/// One occurrence of a name.
#[derive(Debug, Clone)]
pub struct Occ {
    /// Range of the name (combined text of the program).
    pub span: Span,
    /// The symbol.
    pub sym: Sym,
    /// Whether this is the declaration.
    pub decl: bool,
    /// Static type of the expression, when it is one.
    pub ty: Option<Type>,
}

/// A local variable or parameter with the range where it is visible.
#[derive(Debug, Clone)]
pub struct Local {
    /// Variable.
    pub var: VarId,
    /// Name.
    pub name: String,
    /// Declaration of the name.
    pub decl: Span,
    /// Range where the name is visible (from the declaration to the end of its block).
    pub scope: Span,
    /// Kind.
    pub kind: VarKind,
}

/// A declaration that a documentation comment can document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocTarget {
    /// Key: start of the declared name (of the member, for constructors).
    pub key: u32,
    /// Range of the declaration (its statement or member).
    pub item: Span,
    /// The function it declares.
    pub func: Option<FuncId>,
}

/// The index of one program.
#[derive(Debug, Clone, Default)]
pub struct Index {
    /// Occurrences sorted by start.
    pub occs: Vec<Occ>,
    /// Locals and parameters.
    pub locals: Vec<Local>,
    /// Best known type of variables (declared, else the type of their initialiser).
    pub var_types: HashMap<VarId, Type>,
    /// Best known type of globals.
    pub global_types: HashMap<GlobalId, Type>,
    /// Class declarations: statement range and class.
    pub classes: Vec<(Span, ClassId)>,
    /// Static members (keyed by declaring class and name).
    pub statics: HashMap<(ClassId, String), bool>,
    /// Declarations that can be documented.
    pub targets: Vec<DocTarget>,
    /// Documentation comments by declaration key (see [`DocTarget::key`]).
    pub docs: HashMap<u32, Doc>,
    /// Declaration key of user functions, methods and constructors.
    pub func_keys: HashMap<FuncId, u32>,
}

impl Index {
    /// Builds the index of an analysed program.
    pub fn build(program: &Program, analysis: &Analysis) -> Index {
        let mut ix = Indexer {
            a: analysis,
            out: Index::default(),
            blocks: vec![program.span],
            outer: None,
        };
        for s in &program.statements {
            ix.stmt(s);
        }
        let mut out = ix.out;
        out.occs.sort_by_key(|o| (o.span.start, o.span.end));
        out.occs
            .dedup_by(|a, b| a.span == b.span && a.sym == b.sym && a.decl == b.decl);
        out
    }

    /// The occurrence containing a byte offset (a cursor at the end of a name counts).
    pub fn occ_at(&self, offset: usize) -> Option<&Occ> {
        let o = offset as u32;
        let i = self.occs.partition_point(|x| x.span.start <= o);
        self.occs[..i]
            .iter()
            .rev()
            .take(8)
            .find(|x| x.span.start <= o && o <= x.span.end)
    }

    /// Declarations of a symbol.
    pub fn decls(&self, sym: &Sym) -> impl Iterator<Item = &Occ> {
        self.occs.iter().filter(move |o| o.decl && &o.sym == sym)
    }

    /// The documentation of a declaration (by the span of its name).
    pub fn doc_at(&self, name: Span) -> Option<&Doc> {
        self.docs.get(&name.start)
    }

    /// The documentation of a user function, method or constructor.
    pub fn func_doc(&self, f: FuncId) -> Option<&Doc> {
        self.docs.get(self.func_keys.get(&f)?)
    }

    /// The documentation of a symbol: that of its first documented declaration.
    pub fn sym_doc(&self, sym: &Sym) -> Option<&Doc> {
        self.decls(sym).find_map(|d| self.doc_at(d.span))
    }

    /// Every occurrence of a symbol.
    pub fn refs<'a>(&'a self, sym: &'a Sym) -> impl Iterator<Item = &'a Occ> {
        self.occs.iter().filter(move |o| &o.sym == sym)
    }

    /// The innermost class declaration containing an offset.
    pub fn class_at(&self, offset: usize) -> Option<ClassId> {
        let o = offset as u32;
        self.classes
            .iter()
            .filter(|(s, _)| s.start <= o && o <= s.end)
            .min_by_key(|(s, _)| s.end - s.start)
            .map(|&(_, c)| c)
    }

    /// Locals visible at an offset, innermost last.
    pub fn locals_at(&self, offset: usize) -> Vec<&Local> {
        let o = offset as u32;
        let mut v: Vec<&Local> = self
            .locals
            .iter()
            .filter(|l| l.scope.start <= o && o <= l.scope.end && l.decl.end <= o)
            .collect();
        v.sort_by_key(|l| l.decl.start);
        v
    }
}

struct Indexer<'a> {
    a: &'a Analysis,
    out: Index,
    /// Enclosing visibility ranges (blocks, bodies), innermost last.
    blocks: Vec<Span>,
    /// Range of an `export` statement around the declaration being indexed.
    outer: Option<Span>,
}

impl Indexer<'_> {
    fn occ(&mut self, span: Span, sym: Sym, decl: bool, ty: Option<Type>) {
        self.out.occs.push(Occ {
            span,
            sym,
            decl,
            ty,
        });
    }

    fn target(&mut self, key: u32, item: Span, func: Option<FuncId>) {
        let item = self.outer.take().unwrap_or(item);
        self.out.targets.push(DocTarget { key, item, func });
        if let Some(f) = func {
            self.out.func_keys.entry(f).or_insert(key);
        }
    }

    fn scope_end(&self) -> u32 {
        self.blocks.last().map_or(u32::MAX, |s| s.end)
    }

    fn local(&mut self, var: VarId, name: &Ident, scope: Span, decl_ty: Option<Type>) {
        let info = &self.a.vars[var];
        self.out.locals.push(Local {
            var,
            name: name.name.clone(),
            decl: name.span,
            scope,
            kind: info.kind,
        });
        let ty = info
            .declared
            .clone()
            .or(decl_ty)
            .unwrap_or_else(|| info.ty.clone());
        self.out.var_types.insert(var, ty.clone());
        self.occ(name.span, Sym::Local(var), true, Some(ty));
    }

    /// The symbol of a binding.
    fn binding_sym(&self, b: &Binding) -> Option<Sym> {
        Some(match b {
            Binding::Local(v) => Sym::Local(*v),
            Binding::Global(g) => Sym::Global(*g),
            Binding::Function(f) => Sym::Function(self.a.funcs.get(*f)?.name.clone()),
            Binding::Class(c) => Sym::Class(*c),
            Binding::BuiltinClass(n) => Sym::BuiltinClass(n.clone()),
            Binding::System(n) => Sym::System(n.clone()),
            Binding::Constant(n) => Sym::Constant(n.clone()),
            Binding::Field(c, n)
            | Binding::Method(c, n)
            | Binding::StaticField(c, n)
            | Binding::StaticMethod(c, n) => {
                let decl = member_class(self.a, *c, n).unwrap_or(*c);
                Sym::Member(decl, n.clone())
            }
            Binding::This | Binding::ThisClass(_) | Binding::Super(_) | Binding::Unknown => {
                return None;
            }
        })
    }

    fn body(&mut self, b: &Body) {
        match b {
            Body::Block(bl) => self.block(bl),
            Body::Single(s) => {
                self.blocks.push(s.span);
                self.stmt(s);
                self.blocks.pop();
            }
            Body::Empty(_) => {}
        }
    }

    fn block(&mut self, b: &Block) {
        self.blocks.push(b.span);
        for s in &b.statements {
            self.stmt(s);
        }
        self.blocks.pop();
    }

    fn ty(&mut self, t: &TypeExpr) {
        match &t.kind {
            TypeKind::Named(n) => {
                if let Some(&c) = self.a.class_names.get(n) {
                    self.occ(t.span, Sym::Class(c), false, None);
                }
            }
            TypeKind::Generic { name, args } => {
                if let Some(&c) = self.a.class_names.get(name) {
                    let s = Span::new(t.span.start as usize, t.span.start as usize + name.len());
                    self.occ(s, Sym::Class(c), false, None);
                }
                for a in args {
                    self.ty(a);
                }
            }
            TypeKind::Null => {}
            TypeKind::Array(e) | TypeKind::Set(e) => {
                if let Some(e) = e {
                    self.ty(e);
                }
            }
            TypeKind::Map(kv) => {
                if let Some((k, v)) = kv {
                    self.ty(k);
                    self.ty(v);
                }
            }
            TypeKind::Function { params, ret, .. } => {
                for p in params {
                    self.ty(p);
                }
                if let Some(r) = ret {
                    self.ty(r);
                }
            }
            TypeKind::Nullable(t) => self.ty(t),
            TypeKind::Union(ts) => {
                for t in ts {
                    self.ty(t);
                }
            }
        }
    }

    fn params(&mut self, params: &[Param], scope: Span) {
        for p in params {
            if let Some(t) = &p.ty {
                self.ty(t);
            }
            if let Some(d) = &p.default {
                self.expr(d);
            }
            if let Some(v) = self.a.decl(p) {
                self.local(v, &p.name, scope, None);
            }
        }
    }

    fn for_binding(&mut self, b: &ForBinding, scope: Span, init_ty: Option<Type>) {
        if let ForDecl::Typed(t) = &b.decl {
            self.ty(t);
        }
        if let Some(v) = self.a.decl(b) {
            self.local(v, &b.name, scope, init_ty);
        } else if let Some(bd) = self.a.binding(b)
            && let Some(sym) = self.binding_sym(bd)
        {
            self.occ(b.name.span, sym, false, None);
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        match &s.kind {
            StmtKind::Empty | StmtKind::Break | StmtKind::Continue => {}
            StmtKind::Expr(e) => self.expr(e),
            StmtKind::Var(v) => {
                if let DeclKind::Typed(t) = &v.kind {
                    self.ty(t);
                }
                let outer = self.outer.take();
                for item in &v.items {
                    self.outer = outer;
                    self.target(item.name.span.start, s.span, None);
                    let init_ty = item.init.as_ref().map(|i| {
                        self.expr(i);
                        self.a.type_of(i)
                    });
                    if let Some(var) = self.a.decl(item) {
                        let scope = Span {
                            start: item.name.span.start,
                            end: self.scope_end(),
                        };
                        self.local(var, &item.name, scope, init_ty);
                    } else if let Some(&g) = self
                        .a
                        .global_decls
                        .get(&leekscript_analysis::NodeId::of(item))
                    {
                        self.global_item(g, item, init_ty);
                    }
                }
            }
            StmtKind::Global(g) => {
                if let Some(t) = &g.ty {
                    self.ty(t);
                }
                let outer = self.outer.take();
                for item in &g.items {
                    self.outer = outer;
                    self.target(item.name.span.start, s.span, None);
                    let init_ty = item.init.as_ref().map(|i| {
                        self.expr(i);
                        self.a.type_of(i)
                    });
                    if let Some(&id) = self
                        .a
                        .global_decls
                        .get(&leekscript_analysis::NodeId::of(item))
                    {
                        self.global_item(id, item, init_ty);
                    }
                }
            }
            StmtKind::Return(r) => {
                if let Some(v) = &r.value {
                    self.expr(v);
                }
            }
            StmtKind::If(i) => self.if_stmt(i),
            StmtKind::While(w) => {
                self.expr(&w.cond);
                self.body(&w.body);
            }
            StmtKind::DoWhile(d) => {
                self.body(&d.body);
                self.expr(&d.cond);
            }
            StmtKind::For(f) => {
                self.blocks.push(s.span);
                self.expr(&f.init);
                let t = self.a.type_of(&f.init);
                self.for_binding(&f.binding, s.span, Some(t));
                self.expr(&f.cond);
                self.expr(&f.incr);
                self.body(&f.body);
                self.blocks.pop();
            }
            StmtKind::ForIn(f) => {
                self.blocks.push(s.span);
                self.expr(&f.iterable);
                if let Some(k) = &f.key {
                    self.for_binding(k, s.span, None);
                }
                self.for_binding(&f.value, s.span, None);
                self.body(&f.body);
                self.blocks.pop();
            }
            StmtKind::ForIt(f) => {
                self.expr(&f.iterable);
                self.body(&f.body);
            }
            StmtKind::Switch(sw) => {
                self.expr(&sw.subject);
                for c in &sw.clauses {
                    for l in &c.labels {
                        if let SwitchLabel::Case(e) = l {
                            self.expr(e);
                        }
                    }
                    self.blocks.push(c.span);
                    for st in &c.body {
                        self.stmt(st);
                    }
                    self.blocks.pop();
                }
            }
            StmtKind::Block(b) => self.block(b),
            StmtKind::Function(f) => {
                self.target(f.name.span.start, s.span, self.a.func_of(&**f));
                self.occ(f.name.span, Sym::Function(f.name.name.clone()), true, None);
                self.params(&f.params, f.body.span);
                match &f.ret {
                    Some(ReturnSpec::Type(t)) => self.ty(t),
                    Some(ReturnSpec::Guard { ty, .. }) => self.ty(ty),
                    None => {}
                }
                self.block(&f.body);
            }
            StmtKind::Class(c) => self.class(c, s.span),
            StmtKind::Export(ExportDecl::Decl(inner)) => {
                self.outer = Some(s.span);
                self.stmt(inner);
                self.outer = None;
            }
            StmtKind::Include(_)
            | StmtKind::Import(_)
            | StmtKind::Export(_)
            | StmtKind::Package(_)
            | StmtKind::Depends(_) => {}
        }
    }

    fn global_item(&mut self, g: GlobalId, item: &VarItem, init_ty: Option<Type>) {
        let info = &self.a.globals[g];
        let ty = info
            .declared
            .clone()
            .or(init_ty)
            .unwrap_or_else(|| info.ty.clone());
        // The first declaration wins (a later duplicate is an error anyway).
        self.out.global_types.entry(g).or_insert_with(|| ty.clone());
        self.occ(item.name.span, Sym::Global(g), true, Some(ty));
    }

    fn if_stmt(&mut self, i: &IfStmt) {
        self.expr(&i.cond);
        self.body(&i.then_body);
        if let Some(e) = &i.else_branch {
            match &e.kind {
                ElseKind::If(i) => self.if_stmt(i),
                ElseKind::Else(b) => self.body(b),
            }
        }
    }

    fn class(&mut self, c: &ClassDecl, span: Span) {
        let Some(&cid) = self.a.class_names.get(&c.name.name) else {
            return;
        };
        self.out.classes.push((span, cid));
        self.target(c.name.span.start, span, None);
        self.occ(c.name.span, Sym::Class(cid), true, None);
        if let Some(p) = &c.extends {
            if let Some(&pc) = self.a.class_names.get(&p.name) {
                self.occ(p.span, Sym::Class(pc), false, None);
            } else {
                self.occ(p.span, Sym::BuiltinClass(p.name.clone()), false, None);
            }
        }
        for m in &c.members {
            let is_static = m.static_span.is_some();
            match &m.kind {
                MemberKind::Field { ty, name, init } => {
                    self.target(name.span.start, m.span, None);
                    if let Some(t) = ty {
                        self.ty(t);
                    }
                    if let Some(i) = init {
                        self.expr(i);
                    }
                    let declared = self.member_type(cid, &name.name);
                    self.out.statics.insert((cid, name.name.clone()), is_static);
                    self.occ(
                        name.span,
                        Sym::Member(cid, name.name.clone()),
                        true,
                        declared,
                    );
                }
                MemberKind::Method {
                    ret,
                    name,
                    params,
                    guard,
                    body,
                } => {
                    if let Some(t) = ret {
                        self.ty(t);
                    }
                    if let Some((_, t)) = guard {
                        self.ty(t);
                    }
                    self.target(name.span.start, m.span, self.a.func_of(m));
                    self.out.statics.insert((cid, name.name.clone()), is_static);
                    self.occ(name.span, Sym::Member(cid, name.name.clone()), true, None);
                    self.params(params, body.span);
                    self.block(body);
                }
                MemberKind::Constructor { params, body } => {
                    self.target(m.span.start, m.span, self.a.func_of(m));
                    self.params(params, body.span);
                    self.block(body);
                }
            }
        }
    }

    fn member_type(&self, cid: ClassId, name: &str) -> Option<Type> {
        let c = &self.a.classes[cid];
        c.fields
            .iter()
            .chain(&c.static_fields)
            .find(|f| f.name == name)
            .and_then(|f| f.declared.clone())
    }

    /// The class (and whether static members are meant) of a member access receiver.
    fn receiver(&self, obj: &Expr) -> Option<(ClassId, bool)> {
        if let Some(Binding::Super(c)) = self.a.binding(obj) {
            return self.a.classes.get(*c)?.parent.map(|p| (p, false));
        }
        let mut t = self.a.type_of(obj);
        if t.is_any()
            && let ExprKind::Ident(_) = &obj.kind
        {
            t = match self.a.binding(obj) {
                Some(Binding::Local(v)) => self.out.var_types.get(v).cloned().unwrap_or(Type::Any),
                Some(Binding::Global(g)) => {
                    self.out.global_types.get(g).cloned().unwrap_or(Type::Any)
                }
                _ => t,
            };
        }
        class_of_type(&t)
    }

    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Error
            | ExprKind::Number(_)
            | ExprKind::String(_)
            | ExprKind::Bool(_)
            | ExprKind::Null
            | ExprKind::This
            | ExprKind::Class
            | ExprKind::Super => {}
            ExprKind::Ident(_) => {
                if let Some(b) = self.a.binding(e)
                    && let Some(sym) = self.binding_sym(b)
                {
                    let ty = self.a.type_of(e);
                    self.occ(e.span, sym, false, Some(ty));
                }
            }
            ExprKind::Template(parts) => {
                for p in parts {
                    if let TemplatePart::Expr(x) = p {
                        self.expr(x);
                    }
                }
            }
            ExprKind::Array(items) => {
                for x in items {
                    self.expr(x);
                }
            }
            ExprKind::Map(entries) => {
                for m in entries {
                    self.expr(&m.key);
                    self.expr(&m.value);
                }
            }
            ExprKind::Set(items) => {
                for i in items {
                    match i {
                        SetItem::Value(x) => self.expr(x),
                        SetItem::Range(a, b) => {
                            self.expr(a);
                            self.expr(b);
                        }
                    }
                }
            }
            ExprKind::Interval(i) => {
                if let Some(l) = &i.lower {
                    self.expr(l);
                }
                if let Some(u) = &i.upper {
                    self.expr(u);
                }
            }
            ExprKind::Object(fields) => {
                for f in fields {
                    self.expr(&f.value);
                }
            }
            ExprKind::Paren(x) => self.expr(x),
            ExprKind::Unary { operand, .. } | ExprKind::Postfix { operand, .. } => {
                self.expr(operand)
            }
            ExprKind::Binary { left, right, .. } => {
                self.expr(left);
                self.expr(right);
            }
            ExprKind::Ternary {
                cond,
                then,
                otherwise,
            } => {
                self.expr(cond);
                self.expr(then);
                self.expr(otherwise);
            }
            ExprKind::Cast { expr, ty } => {
                self.expr(expr);
                self.ty(ty);
            }
            ExprKind::Call { callee, args } => {
                self.expr(callee);
                for a in args {
                    self.expr(a);
                }
            }
            ExprKind::Index { target, index, .. } => {
                self.expr(target);
                self.expr(index);
            }
            ExprKind::Slice {
                target,
                start,
                end,
                step,
                ..
            } => {
                self.expr(target);
                for x in [start, end, step].into_iter().flatten() {
                    self.expr(x);
                }
            }
            ExprKind::Member { object, name, .. } => {
                self.expr(object);
                let ty = Some(self.a.type_of(e));
                if let Some((cid, _)) = self.receiver(object) {
                    if let Some(decl) = member_class(self.a, cid, &name.name) {
                        self.occ(name.span, Sym::Member(decl, name.name.clone()), false, ty);
                    }
                    return;
                }
                if let Some(Binding::BuiltinClass(class)) = self.a.binding(&**object) {
                    let class = if class == "Number" {
                        "Math"
                    } else {
                        class.as_str()
                    };
                    if let Some(d) = leekscript_runtime::stdlib::FUNCTIONS
                        .iter()
                        .find(|d| d.class == Some(class) && d.method_name() == name.name)
                    {
                        self.occ(name.span, Sym::System(d.name.to_string()), false, ty);
                    }
                    return;
                }
                if self.a.type_of(&**object).is_any() {
                    // Unknown receiver: the member of the only class declaring that name.
                    let mut owners =
                        (0..self.a.classes.len()).filter(|&c| declares(self.a, c, &name.name));
                    if let (Some(c), None) = (owners.next(), owners.next()) {
                        self.occ(name.span, Sym::Member(c, name.name.clone()), false, ty);
                    }
                }
            }
            ExprKind::Function(f) => {
                self.params(&f.params, f.body.span);
                if let Some(t) = &f.ret {
                    self.ty(t);
                }
                self.block(&f.body);
            }
            ExprKind::Lambda(l) => {
                let scope = e.span;
                for p in &l.params {
                    if let Some(t) = &p.ty {
                        self.ty(t);
                    }
                    if let Some(v) = self.a.decl(p) {
                        self.local(v, &p.name, scope, None);
                    }
                }
                if let Some(t) = &l.ret {
                    self.ty(t);
                }
                match &l.body {
                    LambdaBody::Expr(x) => self.expr(x),
                    LambdaBody::Block(b) => self.block(b),
                }
            }
            ExprKind::Match(m) => {
                self.expr(&m.subject);
                for arm in &m.arms {
                    for p in arm.patterns.iter().flatten() {
                        self.expr(p);
                    }
                    self.expr(&arm.value);
                }
            }
        }
    }
}

/// The user class of a type (instances, or class values for static members).
pub fn class_of_type(t: &Type) -> Option<(ClassId, bool)> {
    match t.without_null() {
        Type::Instance(c) => Some((c, false)),
        Type::ClassValue(Some(ClassRef::User(c))) => Some((c, true)),
        _ => None,
    }
}

/// Whether class `c` itself declares a member named `name`.
pub fn declares(a: &Analysis, c: ClassId, name: &str) -> bool {
    let k = &a.classes[c];
    k.fields.iter().any(|f| f.name == name)
        || k.static_fields.iter().any(|f| f.name == name)
        || k.methods.iter().any(|m| m.name == name)
        || k.static_methods.iter().any(|m| m.name == name)
}

/// The class declaring member `name` for an access on class `c` (walking up the parents).
pub fn member_class(a: &Analysis, c: ClassId, name: &str) -> Option<ClassId> {
    if c >= a.classes.len() {
        return None;
    }
    a.class_chain(c).into_iter().find(|&k| declares(a, k, name))
}
