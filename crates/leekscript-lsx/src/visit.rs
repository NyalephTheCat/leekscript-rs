//! A mutable walk over the syntax tree, the base of every lsx pass.
//!
//! Implement [`VisitMut`] and override the hooks you need; each default hook calls the matching
//! `walk_*` function, which visits the children. An override that still wants the children
//! visited calls the `walk_*` function itself (before or after its own work).

use leekscript_syntax::ast::*;

/// Hooks called on every node of a tree, children first or last as the override decides.
pub trait VisitMut {
    /// A statement.
    fn visit_stmt(&mut self, s: &mut Stmt) {
        walk_stmt(self, s);
    }
    /// An expression.
    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
    }
    /// A body of `if`, `else` or a loop.
    fn visit_body(&mut self, b: &mut Body) {
        walk_body(self, b);
    }
    /// A braced block.
    fn visit_block(&mut self, b: &mut Block) {
        walk_block(self, b);
    }
    /// A type annotation.
    fn visit_type(&mut self, _t: &mut TypeExpr) {}
    /// A function, method, constructor or anonymous-function parameter.
    fn visit_param(&mut self, p: &mut Param) {
        walk_param(self, p);
    }
    /// A class member.
    fn visit_member(&mut self, m: &mut ClassMember) {
        walk_member(self, m);
    }
}

/// Visits every top-level statement.
pub fn walk_program<V: VisitMut + ?Sized>(v: &mut V, p: &mut Program) {
    for s in &mut p.statements {
        v.visit_stmt(s);
    }
}

/// Visits a block's statements.
pub fn walk_block<V: VisitMut + ?Sized>(v: &mut V, b: &mut Block) {
    for s in &mut b.statements {
        v.visit_stmt(s);
    }
}

/// Visits a body.
pub fn walk_body<V: VisitMut + ?Sized>(v: &mut V, b: &mut Body) {
    match b {
        Body::Block(block) => v.visit_block(block),
        Body::Single(s) => v.visit_stmt(s),
        Body::Empty(_) => {}
    }
}

/// Visits a parameter's type and default.
pub fn walk_param<V: VisitMut + ?Sized>(v: &mut V, p: &mut Param) {
    if let Some(t) = &mut p.ty {
        v.visit_type(t);
    }
    if let Some(d) = &mut p.default {
        v.visit_expr(d);
    }
}

/// Visits a class member.
pub fn walk_member<V: VisitMut + ?Sized>(v: &mut V, m: &mut ClassMember) {
    match &mut m.kind {
        MemberKind::Field { ty, init, .. } => {
            if let Some(t) = ty {
                v.visit_type(t);
            }
            if let Some(e) = init {
                v.visit_expr(e);
            }
        }
        MemberKind::Method {
            ret,
            params,
            guard,
            body,
            ..
        } => {
            if let Some(t) = ret {
                v.visit_type(t);
            }
            for p in params {
                v.visit_param(p);
            }
            if let Some((_, t)) = guard {
                v.visit_type(t);
            }
            v.visit_block(body);
        }
        MemberKind::Constructor { params, body } => {
            for p in params {
                v.visit_param(p);
            }
            v.visit_block(body);
        }
    }
}

fn walk_var_items<V: VisitMut + ?Sized>(v: &mut V, items: &mut [VarItem]) {
    for item in items {
        if let Some(e) = &mut item.init {
            v.visit_expr(e);
        }
    }
}

fn walk_binding<V: VisitMut + ?Sized>(v: &mut V, b: &mut ForBinding) {
    if let ForDecl::Typed(t) = &mut b.decl {
        v.visit_type(t);
    }
}

fn walk_if<V: VisitMut + ?Sized>(v: &mut V, i: &mut IfStmt) {
    v.visit_expr(&mut i.cond);
    v.visit_body(&mut i.then_body);
    if let Some(e) = &mut i.else_branch {
        match &mut e.kind {
            ElseKind::If(next) => walk_if(v, next),
            ElseKind::Else(body) => v.visit_body(body),
        }
    }
}

/// Visits a statement's children.
pub fn walk_stmt<V: VisitMut + ?Sized>(v: &mut V, s: &mut Stmt) {
    match &mut s.kind {
        StmtKind::Empty
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Include(_)
        | StmtKind::Import(_)
        | StmtKind::Package(_)
        | StmtKind::Depends(_) => {}
        StmtKind::Expr(e) => v.visit_expr(e),
        StmtKind::Var(d) => {
            if let DeclKind::Typed(t) = &mut d.kind {
                v.visit_type(t);
            }
            walk_var_items(v, &mut d.items);
        }
        StmtKind::Global(g) => {
            if let Some(t) = &mut g.ty {
                v.visit_type(t);
            }
            walk_var_items(v, &mut g.items);
        }
        StmtKind::Return(r) => {
            if let Some(e) = &mut r.value {
                v.visit_expr(e);
            }
        }
        StmtKind::If(i) => walk_if(v, i),
        StmtKind::While(w) => {
            v.visit_expr(&mut w.cond);
            v.visit_body(&mut w.body);
        }
        StmtKind::DoWhile(d) => {
            v.visit_body(&mut d.body);
            v.visit_expr(&mut d.cond);
        }
        StmtKind::For(f) => {
            walk_binding(v, &mut f.binding);
            v.visit_expr(&mut f.init);
            v.visit_expr(&mut f.cond);
            v.visit_expr(&mut f.incr);
            v.visit_body(&mut f.body);
        }
        StmtKind::ForIn(f) => {
            if let Some(k) = &mut f.key {
                walk_binding(v, k);
            }
            walk_binding(v, &mut f.value);
            v.visit_expr(&mut f.iterable);
            v.visit_body(&mut f.body);
        }
        StmtKind::ForIt(f) => {
            v.visit_expr(&mut f.iterable);
            v.visit_body(&mut f.body);
        }
        StmtKind::Switch(sw) => {
            v.visit_expr(&mut sw.subject);
            for c in &mut sw.clauses {
                for l in &mut c.labels {
                    if let SwitchLabel::Case(e) = l {
                        v.visit_expr(e);
                    }
                }
                for st in &mut c.body {
                    v.visit_stmt(st);
                }
            }
        }
        StmtKind::Block(b) => v.visit_block(b),
        StmtKind::Function(f) => {
            for p in &mut f.params {
                v.visit_param(p);
            }
            match &mut f.ret {
                Some(ReturnSpec::Type(t)) | Some(ReturnSpec::Guard { ty: t, .. }) => {
                    v.visit_type(t)
                }
                None => {}
            }
            v.visit_block(&mut f.body);
        }
        StmtKind::Class(c) => {
            if let Some(consts) = &mut c.enum_constants {
                for k in consts {
                    if let Some(e) = &mut k.value {
                        v.visit_expr(e);
                    }
                }
            }
            for m in &mut c.members {
                v.visit_member(m);
            }
        }
        StmtKind::Export(ExportDecl::Decl(inner)) => v.visit_stmt(inner),
        StmtKind::Export(ExportDecl::From { .. }) => {}
    }
}

/// Visits an expression's children.
pub fn walk_expr<V: VisitMut + ?Sized>(v: &mut V, e: &mut Expr) {
    match &mut e.kind {
        ExprKind::Error
        | ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::Null
        | ExprKind::Ident(_)
        | ExprKind::This
        | ExprKind::Class
        | ExprKind::Super => {}
        ExprKind::Template(parts) => {
            for p in parts {
                if let TemplatePart::Expr(x) = p {
                    v.visit_expr(x);
                }
            }
        }
        ExprKind::Array(items) => {
            for x in items {
                v.visit_expr(x);
            }
        }
        ExprKind::Map(entries) => {
            for m in entries {
                v.visit_expr(&mut m.key);
                v.visit_expr(&mut m.value);
            }
        }
        ExprKind::Set(items) => {
            for it in items {
                match it {
                    SetItem::Value(x) => v.visit_expr(x),
                    SetItem::Range(a, b) => {
                        v.visit_expr(a);
                        v.visit_expr(b);
                    }
                }
            }
        }
        ExprKind::Interval(i) => {
            if let Some(x) = &mut i.lower {
                v.visit_expr(x);
            }
            if let Some(x) = &mut i.upper {
                v.visit_expr(x);
            }
        }
        ExprKind::Object(fields) => {
            for f in fields {
                v.visit_expr(&mut f.value);
            }
        }
        ExprKind::Paren(x) => v.visit_expr(x),
        ExprKind::Unary { operand, .. } | ExprKind::Postfix { operand, .. } => {
            v.visit_expr(operand)
        }
        ExprKind::Binary { left, right, .. } => {
            v.visit_expr(left);
            v.visit_expr(right);
        }
        ExprKind::Ternary {
            cond,
            then,
            otherwise,
        } => {
            v.visit_expr(cond);
            v.visit_expr(then);
            v.visit_expr(otherwise);
        }
        ExprKind::Cast { expr, ty } => {
            v.visit_expr(expr);
            v.visit_type(ty);
        }
        ExprKind::Call { callee, args } => {
            v.visit_expr(callee);
            for a in args {
                v.visit_expr(a);
            }
        }
        ExprKind::Index { target, index, .. } => {
            v.visit_expr(target);
            v.visit_expr(index);
        }
        ExprKind::Slice {
            target,
            start,
            end,
            step,
            ..
        } => {
            v.visit_expr(target);
            for x in [start, end, step].into_iter().flatten() {
                v.visit_expr(x);
            }
        }
        ExprKind::Member { object, .. } => v.visit_expr(object),
        ExprKind::Function(f) => {
            for p in &mut f.params {
                v.visit_param(p);
            }
            if let Some(t) = &mut f.ret {
                v.visit_type(t);
            }
            v.visit_block(&mut f.body);
        }
        ExprKind::Lambda(l) => {
            for p in &mut l.params {
                if let Some(t) = &mut p.ty {
                    v.visit_type(t);
                }
            }
            if let Some(t) = &mut l.ret {
                v.visit_type(t);
            }
            match &mut l.body {
                LambdaBody::Expr(x) => v.visit_expr(x),
                LambdaBody::Block(b) => v.visit_block(b),
            }
        }
        ExprKind::Match(m) => {
            v.visit_expr(&mut m.subject);
            for arm in &mut m.arms {
                if let Some(ps) = &mut arm.patterns {
                    for p in ps {
                        v.visit_expr(p);
                    }
                }
                v.visit_expr(&mut arm.value);
            }
        }
    }
}
