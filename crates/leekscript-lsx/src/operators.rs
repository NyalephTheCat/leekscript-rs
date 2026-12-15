//! Operator overloading: `@operator("+") Vec plus(Vec o)` in a class makes `a + b` call it when
//! `a` is statically an instance of the class (or of a subclass).
//!
//! The operators: `+ - * / \ % ** < <= > >= == != & | ^ << >>` with one parameter, unary `-`
//! with none (`@operator("-")` with none is the negation). `a + b` becomes `a.plus(b)`;
//! `a += b` (a variable `a`) becomes `a = a.plus(b)`. The static type comes from the analysis,
//! and for an untyped local from what it is given: every value (initialiser, assignments) of
//! one class. A value whose class is not known (an untyped parameter, an array element) keeps
//! the LeekScript operator. Overloaded `==` also answers `x == null`: the method must handle it.

use std::collections::HashMap;

use leekscript_analysis::{Analysis, Binding, ClassId, NodeId, Type, VarId, analyze_program};
use leekscript_syntax::ast::*;

use crate::compile::Error;
use crate::visit::*;

/// Rounds of analysis and rewriting (`a + b + c` rewrites its inner sum first).
const ROUNDS: usize = 8;

fn binary(op: &str) -> Option<BinaryOp> {
    use BinaryOp::*;
    Some(match op {
        "+" => Add,
        "-" => Sub,
        "*" => Mul,
        "/" => Div,
        "\\" => IntDiv,
        "%" => Mod,
        "**" => Pow,
        "<" => Lt,
        "<=" => Le,
        ">" => Gt,
        ">=" => Ge,
        "==" => Eq,
        "!=" => Ne,
        "&" => BitAnd,
        "|" => BitOr,
        "^" => BitXor,
        "<<" => Shl,
        ">>" => Shr,
        _ => return None,
    })
}

/// The operator a compound assignment applies.
fn compound(op: BinaryOp) -> Option<BinaryOp> {
    use BinaryOp::*;
    Some(match op {
        AddAssign => Add,
        SubAssign => Sub,
        MulAssign => Mul,
        DivAssign => Div,
        IntDivAssign => IntDiv,
        ModAssign => Mod,
        PowAssign => Pow,
        ShlAssign => Shl,
        _ => return None,
    })
}

/// What the operators of a class call.
#[derive(Default, Clone)]
struct Operators {
    binary: Vec<(BinaryOp, String)>,
    negate: Option<String>,
}

/// Rewrites the overloaded operators of `program` (spans in `source`).
pub fn run(program: &mut Program, source: &str) -> Vec<Error> {
    let mut errors = Vec::new();
    let mut by_class: HashMap<String, Operators> = HashMap::new();
    for s in &program.statements {
        let StmtKind::Class(c) = &s.kind else {
            continue;
        };
        for m in &c.members {
            let Some(a) = m.annotations.iter().find(|a| a.name.name == "operator") else {
                continue;
            };
            let MemberKind::Method { name, params, .. } = &m.kind else {
                errors.push(Error::new("@operator applies to a method", a.span));
                continue;
            };
            if m.static_span.is_some() {
                errors.push(Error::new(
                    "@operator applies to an instance method",
                    a.span,
                ));
                continue;
            }
            let op = match a.args.as_slice() {
                [AnnotationArg { name: None, value }] => match &value.kind {
                    ExprKind::String(s) => s.value.clone(),
                    _ => String::new(),
                },
                _ => String::new(),
            };
            let ops = by_class.entry(c.name.name.clone()).or_default();
            match (binary(&op), params.len()) {
                (Some(BinaryOp::Sub), 0) => ops.negate = Some(name.name.clone()),
                (Some(b), 1) => ops.binary.push((b, name.name.clone())),
                (Some(_), _) => errors.push(Error::new(
                    format!(
                        "@operator(\"{op}\") {}: one parameter (none for a negation)",
                        name.name
                    ),
                    a.span,
                )),
                (None, _) => errors.push(Error::new(
                    format!("@operator: unknown operator \"{op}\""),
                    a.span,
                )),
            }
        }
    }
    if by_class.is_empty() || !errors.is_empty() {
        return errors;
    }
    for _ in 0..ROUNDS {
        let a = analyze_program(program, source, 5, false);
        // Optimistic: the initialisers' classes, then the locals some write disagrees with
        // removed until none does.
        let mut locals: HashMap<VarId, ClassId> = HashMap::new();
        let mut inits_only = true;
        for _ in 0..ROUNDS {
            let mut infer = Infer {
                classes: Classes {
                    a: &a,
                    locals: &locals,
                },
                inits_only,
                seen: HashMap::new(),
            };
            walk_program(&mut infer, program);
            let next: HashMap<VarId, ClassId> = infer
                .seen
                .into_iter()
                .filter_map(|(v, c)| Some((v, c?)))
                .collect();
            let stable = !inits_only && next == locals;
            locals = next;
            inits_only = false;
            if stable {
                break;
            }
        }
        let mut plan = Plan {
            classes: Classes {
                a: &a,
                locals: &locals,
            },
            by_class: &by_class,
            rewrites: HashMap::new(),
            errors: &mut errors,
        };
        walk_program(&mut plan, program);
        if plan.rewrites.is_empty() {
            break;
        }
        let rewrites = plan.rewrites;
        walk_program(&mut Apply { rewrites }, program);
    }
    errors
}

/// The classes of values.
struct Classes<'a> {
    a: &'a Analysis,
    /// Untyped locals holding instances of one class.
    locals: &'a HashMap<VarId, ClassId>,
}

impl Classes<'_> {
    /// The class of `e`'s values: its static type, an inferred local's class, or the declared
    /// return class of a method called on a value of known class.
    fn class_of(&self, e: &Expr) -> Option<ClassId> {
        if let Some(&Type::Instance(c)) = self.a.types.get(&NodeId::of(e)) {
            return Some(c);
        }
        match &e.kind {
            ExprKind::Paren(x) => self.class_of(x),
            ExprKind::Ident(_) => match self.a.bindings.get(&NodeId::of(e)) {
                Some(Binding::Local(v)) => self.locals.get(v).copied(),
                _ => None,
            },
            ExprKind::Call { callee, .. } => {
                let ExprKind::Member { object, name, .. } = &callee.kind else {
                    return None;
                };
                let mut c = self.class_of(object)?;
                loop {
                    let info = self.a.classes.get(c)?;
                    if let Some(m) = info.methods.iter().find(|m| m.name == name.name) {
                        let f = self.a.funcs.get(m.func)?;
                        return match f.ret {
                            Type::Instance(r) if f.ret_declared => Some(r),
                            _ => None,
                        };
                    }
                    c = info.parent?;
                }
            }
            _ => None,
        }
    }
}

/// The class of each untyped local's values (`None`: not one class).
struct Infer<'a> {
    classes: Classes<'a>,
    /// First round: the initialisers only.
    inits_only: bool,
    seen: HashMap<VarId, Option<ClassId>>,
}

impl Infer<'_> {
    fn write(&mut self, v: VarId, value: Option<&Expr>) {
        let class = value.and_then(|e| self.classes.class_of(e));
        let entry = self.seen.entry(v).or_insert(class);
        if *entry != class {
            *entry = None;
        }
    }
}

impl VisitMut for Infer<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Var(d) = &s.kind
            && matches!(d.kind, DeclKind::Var(_))
        {
            for i in &d.items {
                if let Some(&v) = self.classes.a.decls.get(&NodeId::of(i)) {
                    self.write(v, i.init.as_ref());
                }
            }
        }
        walk_stmt(self, s);
    }

    fn visit_param(&mut self, p: &mut Param) {
        if let Some(&v) = self.classes.a.decls.get(&NodeId::of(p)) {
            self.seen.insert(v, None);
        }
        walk_param(self, p);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Binary {
            op, left, right, ..
        } = &e.kind
            && !self.inits_only
            && op.is_assignment()
            && let Some(Binding::Local(v)) = self.classes.a.bindings.get(&NodeId::of(&**left))
        {
            // A compound assignment keeps the class (its operator is the class's).
            if *op == BinaryOp::Assign {
                self.write(*v, Some(right));
            }
        }
        if let ExprKind::Unary {
            op: UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::Ref,
            operand,
            ..
        }
        | ExprKind::Postfix { operand, .. } = &e.kind
            && let Some(Binding::Local(v)) = self.classes.a.bindings.get(&NodeId::of(&**operand))
        {
            self.seen.insert(*v, None);
        }
        walk_expr(self, e);
    }
}

struct Plan<'a> {
    classes: Classes<'a>,
    by_class: &'a HashMap<String, Operators>,
    /// Node → method to call.
    rewrites: HashMap<NodeId, String>,
    errors: &'a mut Vec<Error>,
}

impl Plan<'_> {
    /// The operators of `e`'s class (or its nearest parent having some).
    fn operators(&self, e: &Expr) -> Option<&Operators> {
        let mut c = self.classes.class_of(e)?;
        loop {
            let info = self.classes.a.classes.get(c)?;
            if let Some(o) = self.by_class.get(&info.name) {
                return Some(o);
            }
            c = info.parent?;
        }
    }
}

impl VisitMut for Plan<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        let method = match &e.kind {
            ExprKind::Binary { op, left, .. } => {
                let (op, assign) = match compound(*op) {
                    Some(o) => (o, true),
                    None => (*op, false),
                };
                let m = self
                    .operators(left)
                    .and_then(|o| o.binary.iter().find(|(b, _)| *b == op))
                    .map(|(_, m)| m.clone());
                if m.is_some() && assign && !matches!(left.kind, ExprKind::Ident(_)) {
                    self.errors.push(Error::new(
                        "an overloaded compound assignment needs a variable on the left",
                        e.span,
                    ));
                    return;
                }
                m
            }
            ExprKind::Unary {
                op: UnaryOp::Neg,
                operand,
                ..
            } => self.operators(operand).and_then(|o| o.negate.clone()),
            _ => None,
        };
        if let Some(m) = method {
            self.rewrites.insert(NodeId::of(e), m);
        }
    }
}

struct Apply {
    rewrites: HashMap<NodeId, String>,
}

fn call(object: Expr, method: &str, args: Vec<Expr>, span: leekscript_syntax::Span) -> Expr {
    Expr {
        kind: ExprKind::Call {
            callee: Box::new(Expr {
                kind: ExprKind::Member {
                    object: Box::new(object),
                    name: Ident {
                        name: method.to_string(),
                        span,
                    },
                    optional: false,
                },
                span,
            }),
            args,
        },
        span,
    }
}

impl VisitMut for Apply {
    fn visit_expr(&mut self, e: &mut Expr) {
        let method = self.rewrites.remove(&NodeId::of(e));
        walk_expr(self, e);
        let Some(m) = method else {
            return;
        };
        let span = e.span;
        let kind = std::mem::replace(&mut e.kind, ExprKind::Null);
        e.kind = match kind {
            ExprKind::Binary {
                op, left, right, ..
            } if compound(op).is_some() => ExprKind::Binary {
                op: BinaryOp::Assign,
                op_span: span,
                left: left.clone(),
                right: Box::new(call(*left, &m, vec![*right], span)),
            },
            ExprKind::Binary { left, right, .. } => call(*left, &m, vec![*right], span).kind,
            ExprKind::Unary { operand, .. } => call(*operand, &m, Vec::new(), span).kind,
            other => other,
        };
    }
}
