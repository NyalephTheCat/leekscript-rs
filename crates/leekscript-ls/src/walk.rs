//! A generic walk over the syntax tree, for the features that look at every node (inlay hints,
//! code actions, folding and selection ranges, call hierarchy).

use leekscript_syntax::Span;
use leekscript_syntax::ast::*;

/// A node met by [`walk`].
#[derive(Debug, Clone, Copy)]
pub enum Node<'a> {
    /// A statement.
    Stmt(&'a Stmt),
    /// An expression.
    Expr(&'a Expr),
    /// A braced block.
    Block(&'a Block),
    /// A class member.
    Member(&'a ClassMember),
    /// A parameter of a function, method, constructor or function expression.
    Param(&'a Param),
    /// A clause of a `switch`.
    Clause(&'a SwitchClause),
    /// An arm of a `match`.
    Arm(&'a MatchArm),
}

impl Node<'_> {
    /// The node's source range.
    pub fn span(&self) -> Span {
        match self {
            Node::Stmt(s) => s.span,
            Node::Expr(e) => e.span,
            Node::Block(b) => b.span,
            Node::Member(m) => m.span,
            Node::Param(p) => p.span,
            Node::Clause(c) => c.span,
            Node::Arm(a) => a.span,
        }
    }
}

/// Walks statements depth first, calling `f(node, true)` before a node's children (`false`
/// from it skips them) and `f(node, false)` after them.
pub fn walk<'a>(stmts: &'a [Stmt], f: &mut dyn FnMut(Node<'a>, bool) -> bool) {
    let mut w = Walker { f };
    for s in stmts {
        w.stmt(s);
    }
}

/// Walks one expression like [`walk`].
pub fn walk_expr<'a>(e: &'a Expr, f: &mut dyn FnMut(Node<'a>, bool) -> bool) {
    Walker { f }.expr(e);
}

struct Walker<'f, 'a> {
    f: &'f mut dyn FnMut(Node<'a>, bool) -> bool,
}

impl<'a> Walker<'_, 'a> {
    fn node(&mut self, n: Node<'a>, children: impl FnOnce(&mut Self)) {
        if (self.f)(n, true) {
            children(self);
        }
        (self.f)(n, false);
    }

    fn block(&mut self, b: &'a Block) {
        self.node(Node::Block(b), |w| {
            for s in &b.statements {
                w.stmt(s);
            }
        });
    }

    fn body(&mut self, b: &'a Body) {
        match b {
            Body::Block(b) => self.block(b),
            Body::Single(s) => self.stmt(s),
            Body::Empty(_) => {}
        }
    }

    fn params(&mut self, params: &'a [Param]) {
        for p in params {
            self.node(Node::Param(p), |w| {
                if let Some(d) = &p.default {
                    w.expr(d);
                }
            });
        }
    }

    fn opt(&mut self, e: Option<&'a Expr>) {
        if let Some(e) = e {
            self.expr(e);
        }
    }

    fn if_stmt(&mut self, i: &'a IfStmt) {
        self.expr(&i.cond);
        self.body(&i.then_body);
        if let Some(e) = &i.else_branch {
            match &e.kind {
                ElseKind::If(i) => self.if_stmt(i),
                ElseKind::Else(b) => self.body(b),
            }
        }
    }

    fn stmt(&mut self, s: &'a Stmt) {
        self.node(Node::Stmt(s), |w| match &s.kind {
            StmtKind::Empty
            | StmtKind::Break
            | StmtKind::Continue
            | StmtKind::Include(_)
            | StmtKind::Import(_)
            | StmtKind::Package(_)
            | StmtKind::Depends(_)
            | StmtKind::Export(ExportDecl::From { .. }) => {}
            StmtKind::Expr(e) => w.expr(e),
            StmtKind::Var(v) => {
                for i in &v.items {
                    w.opt(i.init.as_ref());
                }
            }
            StmtKind::Global(g) => {
                for i in &g.items {
                    w.opt(i.init.as_ref());
                }
            }
            StmtKind::Return(r) => w.opt(r.value.as_ref()),
            StmtKind::If(i) => w.if_stmt(i),
            StmtKind::While(x) => {
                w.expr(&x.cond);
                w.body(&x.body);
            }
            StmtKind::DoWhile(x) => {
                w.body(&x.body);
                w.expr(&x.cond);
            }
            StmtKind::For(f) => {
                w.expr(&f.init);
                w.expr(&f.cond);
                w.expr(&f.incr);
                w.body(&f.body);
            }
            StmtKind::ForIn(f) => {
                w.expr(&f.iterable);
                w.body(&f.body);
            }
            StmtKind::ForIt(f) => {
                w.expr(&f.iterable);
                w.body(&f.body);
            }
            StmtKind::Switch(sw) => {
                w.expr(&sw.subject);
                for c in &sw.clauses {
                    w.node(Node::Clause(c), |w| {
                        for l in &c.labels {
                            if let SwitchLabel::Case(e) = l {
                                w.expr(e);
                            }
                        }
                        for s in &c.body {
                            w.stmt(s);
                        }
                    });
                }
            }
            StmtKind::Block(b) => w.block(b),
            StmtKind::Function(f) => {
                w.params(&f.params);
                w.block(&f.body);
            }
            StmtKind::Class(c) => {
                for m in &c.members {
                    w.node(Node::Member(m), |w| match &m.kind {
                        MemberKind::Field { init, .. } => w.opt(init.as_ref()),
                        MemberKind::Method { params, body, .. }
                        | MemberKind::Constructor { params, body } => {
                            w.params(params);
                            w.block(body);
                        }
                    });
                }
            }
            StmtKind::Export(ExportDecl::Decl(inner)) => w.stmt(inner),
        });
    }

    fn expr(&mut self, e: &'a Expr) {
        self.node(Node::Expr(e), |w| match &e.kind {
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
                        w.expr(x);
                    }
                }
            }
            ExprKind::Array(items) => {
                for x in items {
                    w.expr(x);
                }
            }
            ExprKind::Map(entries) => {
                for m in entries {
                    w.expr(&m.key);
                    w.expr(&m.value);
                }
            }
            ExprKind::Set(items) => {
                for i in items {
                    match i {
                        SetItem::Value(x) => w.expr(x),
                        SetItem::Range(a, b) => {
                            w.expr(a);
                            w.expr(b);
                        }
                    }
                }
            }
            ExprKind::Interval(i) => {
                w.opt(i.lower.as_deref());
                w.opt(i.upper.as_deref());
            }
            ExprKind::Object(fields) => {
                for f in fields {
                    w.expr(&f.value);
                }
            }
            ExprKind::Paren(x) => w.expr(x),
            ExprKind::Unary { operand, .. } | ExprKind::Postfix { operand, .. } => w.expr(operand),
            ExprKind::Binary { left, right, .. } => {
                w.expr(left);
                w.expr(right);
            }
            ExprKind::Ternary {
                cond,
                then,
                otherwise,
            } => {
                w.expr(cond);
                w.expr(then);
                w.expr(otherwise);
            }
            ExprKind::Cast { expr, .. } => w.expr(expr),
            ExprKind::Call { callee, args } => {
                w.expr(callee);
                for a in args {
                    w.expr(a);
                }
            }
            ExprKind::Index { target, index, .. } => {
                w.expr(target);
                w.expr(index);
            }
            ExprKind::Slice {
                target,
                start,
                end,
                step,
                ..
            } => {
                w.expr(target);
                for x in [start, end, step].into_iter().flatten() {
                    w.expr(x);
                }
            }
            ExprKind::Member { object, .. } => w.expr(object),
            ExprKind::Function(f) => {
                w.params(&f.params);
                w.block(&f.body);
            }
            ExprKind::Lambda(l) => match &l.body {
                LambdaBody::Expr(x) => w.expr(x),
                LambdaBody::Block(b) => w.block(b),
            },
            ExprKind::Match(m) => {
                w.expr(&m.subject);
                for arm in &m.arms {
                    w.node(Node::Arm(arm), |w| {
                        for p in arm.patterns.iter().flatten() {
                            w.expr(p);
                        }
                        w.expr(&arm.value);
                    });
                }
            }
        });
    }
}
