//! Interfaces: `interface Shape { area(); describe() { return "area " + area() } }`, then
//! `class Square implements Shape`.
//!
//! An interface lists methods: a bodiless one is required (every implementing class defines it
//! or inherits it, taking that many arguments), one with a body is a default, copied into the
//! implementing classes that have no method of that name. `interface I extends J, K` adds J's
//! and K's methods. Calls need nothing: LeekScript dispatches dynamically. The interface itself
//! disappears from the output: a type naming it becomes `any`, and `x instanceof Shape` becomes
//! `(x instanceof Square || x instanceof Circle …)` over the implementing classes (for a value
//! other than a variable, a call to a generated `__lsxIsShape(v)` doing that test).

use std::collections::{HashMap, HashSet};

use leekscript_syntax::Span;
use leekscript_syntax::ast::*;

use crate::compile::Error;
use crate::visit::*;

/// Prefix of the generated `instanceof` helpers.
const IS: &str = "__lsxIs";

/// Deepest `interface … extends …` chain followed (a longer one is a cycle).
const MAX_DEPTH: usize = 64;

struct Interface {
    decl: ClassDecl,
}

/// A method of an interface.
#[derive(Clone)]
struct Method {
    interface: String,
    name: String,
    /// Arguments it is called with.
    arity: usize,
    /// The default (`None`: required).
    default: Option<ClassMember>,
}

fn arity_range(params: &[Param]) -> (usize, usize) {
    (
        params.iter().filter(|p| p.default.is_none()).count(),
        params.len(),
    )
}

/// Rewrites the interfaces of `program`.
pub fn run(program: &mut Program) -> Vec<Error> {
    let mut errors = Vec::new();
    let mut interfaces: HashMap<String, Interface> = HashMap::new();
    let mut order = Vec::new();
    program.statements.retain(|s| match &s.kind {
        StmtKind::Class(c) if c.interface => {
            order.push(c.name.name.clone());
            interfaces.insert(
                c.name.name.clone(),
                Interface {
                    decl: (**c).clone(),
                },
            );
            false
        }
        _ => true,
    });
    if interfaces.is_empty() {
        return errors;
    }
    // The methods of each interface, its parents' included.
    let mut methods: HashMap<String, Vec<Method>> = HashMap::new();
    for name in &order {
        let i = &interfaces[name];
        for m in &i.decl.members {
            match &m.kind {
                MemberKind::Method { .. } if m.static_span.is_none() => {}
                _ => errors.push(Error::new(
                    format!("interface {name}: instance methods only"),
                    m.span,
                )),
            }
        }
        for p in &i.decl.implements {
            if !interfaces.contains_key(&p.name) {
                errors.push(Error::new(
                    format!(
                        "interface {name} extends {}, which is not an interface",
                        p.name
                    ),
                    p.span,
                ));
            }
        }
        match collect(name, &interfaces, 0) {
            Some(ms) => {
                methods.insert(name.clone(), ms);
            }
            None => errors.push(Error::new(
                format!("interface {name} extends itself"),
                i.decl.name.span,
            )),
        }
    }
    if !errors.is_empty() {
        return errors;
    }

    // Classes, parents first (a default copied into a parent is inherited).
    let classes: HashMap<String, usize> = program
        .statements
        .iter()
        .enumerate()
        .filter_map(|(k, s)| match &s.kind {
            StmtKind::Class(c) if !c.is_enum() => Some((c.name.name.clone(), k)),
            _ => None,
        })
        .collect();
    let parent = |program: &Program, k: usize| match &program.statements[k].kind {
        StmtKind::Class(c) => c
            .extends
            .as_ref()
            .and_then(|p| classes.get(&p.name).copied()),
        _ => None,
    };
    let depth = |program: &Program, mut k: usize| {
        let mut d = 0;
        while let Some(p) = parent(program, k) {
            d += 1;
            k = p;
            if d > MAX_DEPTH {
                break;
            }
        }
        d
    };
    let mut ordered: Vec<usize> = classes.values().copied().collect();
    ordered.sort_by_key(|&k| (depth(program, k), k));
    // Interface → classes implementing it (directly, or through a parent or an interface).
    let mut implementers: HashMap<String, HashSet<usize>> = HashMap::new();
    for &k in &ordered {
        let StmtKind::Class(c) = &program.statements[k].kind else {
            continue;
        };
        if let Some(p) = &c.extends
            && interfaces.contains_key(&p.name)
        {
            errors.push(Error::new(
                format!(
                    "class {} extends interface {}: use implements",
                    c.name.name, p.name
                ),
                p.span,
            ));
        }
        let mut own: Vec<Method> = Vec::new();
        for i in &c.implements {
            match methods.get(&i.name) {
                Some(ms) => own.extend(ms.iter().cloned()),
                None => errors.push(Error::new(
                    format!(
                        "class {} implements {}, which is not an interface",
                        c.name.name, i.name
                    ),
                    i.span,
                )),
            }
        }
        let mut names: HashSet<String> = own.iter().map(|m| m.interface.clone()).collect();
        if let Some(p) = parent(program, k) {
            for (i, ks) in &implementers {
                if ks.contains(&p) {
                    names.insert(i.clone());
                }
            }
        }
        for i in names {
            implementers.entry(i).or_default().insert(k);
        }
        // Each method: defined (here or in a parent), else a single default.
        let mut defaults: Vec<ClassMember> = Vec::new();
        let mut done: HashSet<String> = HashSet::new();
        for m in &own {
            if !done.insert(m.name.clone()) {
                continue;
            }
            let class_name = c.name.name.clone();
            match find(program, &classes, k, &m.name) {
                Some((min, max)) => {
                    for o in own.iter().filter(|o| o.name == m.name) {
                        if o.arity < min || o.arity > max {
                            errors.push(Error::new(
                                format!(
                                    "{class_name}.{} does not take {} arguments as in {}",
                                    m.name, o.arity, o.interface
                                ),
                                c.name.span,
                            ));
                        }
                    }
                }
                None => {
                    let with: Vec<&Method> = own
                        .iter()
                        .filter(|o| o.name == m.name && o.default.is_some())
                        .collect();
                    match with.as_slice() {
                        [] => errors.push(Error::new(
                            format!(
                                "class {class_name} implements {} but has no method {}({} parameters)",
                                m.interface, m.name, m.arity
                            ),
                            c.name.span,
                        )),
                        [d] => defaults.push(d.default.clone().expect("a default")),
                        [a, b, ..] if a.interface != b.interface => errors.push(Error::new(
                            format!(
                                "class {class_name}: {}.{} and {}.{} both have a default; define {class_name}.{}",
                                a.interface, m.name, b.interface, m.name, m.name
                            ),
                            c.name.span,
                        )),
                        [d, ..] => defaults.push(d.default.clone().expect("a default")),
                    }
                }
            }
        }
        if let StmtKind::Class(c) = &mut program.statements[k].kind {
            c.members.extend(defaults);
            c.implements.clear();
        }
    }
    if !errors.is_empty() {
        return errors;
    }

    // The implementing classes no parent of which implements the interface.
    let roots: HashMap<String, Vec<String>> = order
        .iter()
        .map(|i| {
            let ks = implementers.get(i).cloned().unwrap_or_default();
            let mut names: Vec<(usize, String)> = ks
                .iter()
                .filter(|&&k| parent(program, k).is_none_or(|p| !ks.contains(&p)))
                .filter_map(|&k| match &program.statements[k].kind {
                    StmtKind::Class(c) => Some((k, c.name.name.clone())),
                    _ => None,
                })
                .collect();
            names.sort();
            (i.clone(), names.into_iter().map(|(_, n)| n).collect())
        })
        .collect();
    let mut erase = Erase {
        roots: &roots,
        helpers: Vec::new(),
    };
    walk_program(&mut erase, program);
    let span = program
        .statements
        .first()
        .map_or(Span::new(0, 0), |s| s.span);
    let mut helpers = erase.helpers;
    helpers.sort();
    for (k, i) in helpers.into_iter().enumerate() {
        let v = ident("v", span);
        let test = is(&roots[&i], &v, span, span);
        program.statements.insert(
            k,
            Stmt {
                kind: StmtKind::Function(Box::new(FunctionDecl {
                    annotations: Vec::new(),
                    name: Ident {
                        name: format!("{IS}{i}"),
                        span,
                    },
                    type_params: Vec::new(),
                    params: vec![Param {
                        ty: None,
                        reference: None,
                        name: Ident {
                            name: "v".into(),
                            span,
                        },
                        default: None,
                        span,
                    }],
                    ret: None,
                    body: Block {
                        statements: vec![Stmt {
                            kind: StmtKind::Return(ReturnStmt {
                                optional: false,
                                value: Some(test),
                            }),
                            span,
                        }],
                        span,
                    },
                })),
                span,
            },
        );
    }
    errors
}

/// The methods of interface `name` and of those it extends (`None`: a cycle).
fn collect(
    name: &str,
    interfaces: &HashMap<String, Interface>,
    depth: usize,
) -> Option<Vec<Method>> {
    if depth > MAX_DEPTH {
        return None;
    }
    let i = interfaces.get(name)?;
    let mut ms = Vec::new();
    for p in &i.decl.implements {
        if interfaces.contains_key(&p.name) {
            ms.extend(collect(&p.name, interfaces, depth + 1)?);
        }
    }
    for m in &i.decl.members {
        if let MemberKind::Method {
            name: n,
            params,
            body,
            ..
        } = &m.kind
        {
            let required = body.span.start == body.span.end;
            let member = m.clone();
            ms.push(Method {
                interface: name.to_string(),
                name: n.name.clone(),
                arity: params.len(),
                default: (!required).then_some(member),
            });
        }
    }
    Some(ms)
}

/// The argument counts class `k` (or a parent) accepts for its method `name`.
fn find(
    program: &Program,
    classes: &HashMap<String, usize>,
    mut k: usize,
    name: &str,
) -> Option<(usize, usize)> {
    for _ in 0..=MAX_DEPTH {
        let StmtKind::Class(c) = &program.statements[k].kind else {
            return None;
        };
        let found = c.members.iter().find_map(|m| match &m.kind {
            MemberKind::Method {
                name: n, params, ..
            } if n.name == name && m.static_span.is_none() => Some(arity_range(params)),
            _ => None,
        });
        if found.is_some() {
            return found;
        }
        k = *classes.get(&c.extends.as_ref()?.name)?;
    }
    None
}

struct Erase<'a> {
    roots: &'a HashMap<String, Vec<String>>,
    /// Interfaces needing an `instanceof` helper.
    helpers: Vec<String>,
}

/// `(v instanceof A || v instanceof B …)` (`false` with no class).
fn is(classes: &[String], v: &Expr, op_span: Span, span: Span) -> Expr {
    let tests = classes.iter().map(|c| Expr {
        kind: ExprKind::Binary {
            op: BinaryOp::Instanceof,
            op_span,
            left: Box::new(v.clone()),
            right: Box::new(ident(c, span)),
        },
        span,
    });
    let any = tests
        .reduce(|a, b| Expr {
            kind: ExprKind::Binary {
                op: BinaryOp::Or,
                op_span: span,
                left: Box::new(a),
                right: Box::new(b),
            },
            span,
        })
        .unwrap_or(Expr {
            kind: ExprKind::Bool(false),
            span,
        });
    Expr {
        kind: ExprKind::Paren(Box::new(any)),
        span,
    }
}

impl Erase<'_> {
    fn ty(&self, t: &mut TypeExpr) {
        match &mut t.kind {
            TypeKind::Named(n) if self.roots.contains_key(n) => *n = "any".into(),
            TypeKind::Array(Some(x)) | TypeKind::Set(Some(x)) | TypeKind::Nullable(x) => self.ty(x),
            TypeKind::Map(Some((k, v))) => {
                self.ty(k);
                self.ty(v);
            }
            TypeKind::Function { params, ret, .. } => {
                params.iter_mut().for_each(|p| self.ty(p));
                if let Some(r) = ret {
                    self.ty(r);
                }
            }
            TypeKind::Generic { args, .. } | TypeKind::Union(args) => {
                args.iter_mut().for_each(|a| self.ty(a));
            }
            _ => {}
        }
    }
}

fn ident(name: &str, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Ident(name.to_string()),
        span,
    }
}

impl VisitMut for Erase<'_> {
    fn visit_type(&mut self, t: &mut TypeExpr) {
        self.ty(t);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        let ExprKind::Binary {
            op: BinaryOp::Instanceof,
            left,
            right,
            op_span,
        } = &e.kind
        else {
            return;
        };
        let ExprKind::Ident(i) = &right.kind else {
            return;
        };
        let Some(classes) = self.roots.get(i) else {
            return;
        };
        let span = e.span;
        if matches!(left.kind, ExprKind::Ident(_) | ExprKind::This) {
            *e = is(classes, left, *op_span, span);
            return;
        }
        if !self.helpers.contains(i) {
            self.helpers.push(i.clone());
        }
        let name = format!("{IS}{i}");
        let ExprKind::Binary { left, .. } = std::mem::replace(&mut e.kind, ExprKind::Null) else {
            unreachable!()
        };
        e.kind = ExprKind::Call {
            callee: Box::new(ident(&name, span)),
            args: vec![*left],
        };
    }
}
