//! Multi-field value classes: `@value class C { T1 f1 … Tn fn }` (two fields or more) is a
//! group of variables, one per field. There is no object at run time.
//!
//! ```text
//! @value class Pair {
//!     integer lo
//!     integer hi
//!     Pair or(Pair o) { return new Pair(lo | o.lo, hi | o.hi) }
//!     boolean has(integer i) { return i < 64 ? testBit(lo, i) : testBit(hi, i - 64) }
//! }
//! Pair a = new Pair(1, 0)       // integer a__lo = 1; integer a__hi = 0
//! Pair b = a.or(c)              // var __lsxDs1 = Pair_or(a__lo, a__hi, c__lo, c__hi), …
//! if (b.has(70)) …              // Pair_has(b__lo, b__hi, 70)
//! ```
//!
//! - A local or parameter `C x` is the typed variables `x__f1`, …, `x__fn`. Declared `C`, or
//!   `var` given a value of `C`.
//! - A value of `C`: `new C(a1, …, an)` (or `C(…)`), such a variable, or a call of a function
//!   or method declared to return `C`. It may initialise or be assigned to a variable, be
//!   returned, or passed to a parameter of type `C` (a construction or a variable there); its
//!   fields are read (`x.f`, also written: `x.f = …`) and its methods called on a variable or
//!   a construction.
//! - A function returning `C` returns the array of the fields; the callers destructure it:
//!   with [`crate::tuples`] only one value goes through the return, the others through
//!   globals.
//! - Instance methods become functions over the fields first (`C_m(x__f1, …, x__fn, …)`).
//!   They may not assign the fields (return a new value instead). Static members stay in the
//!   class.
//!
//! - A global `global C X = new C(…)` is the globals `X__f1`, …, `X__fn`; the functions use it
//!   as a variable of `C` (a local of the same name hides it).
//!
//! Not supported (errors): values stored in arrays, maps or fields, compared,
//! converted, or passed where the type is not `C`; lambdas with parameters of type `C`.

use std::collections::{HashMap, HashSet};

use leekscript_syntax::Span;
use leekscript_syntax::ast::*;

use crate::compile::Error;
use crate::visit::*;

/// The fields of the method receiver.
const THIS: &str = "__lsxV";
/// Prefix of the destructuring temporaries ([`crate::tuples::DESTRUCTURE`] followed by `s`).
const TEMP: &str = "__lsxDs";

struct Struct {
    fields: Vec<(String, TypeExpr)>,
    /// Instance method → its function.
    methods: HashMap<String, String>,
    /// Static fields and methods (qualified in the methods made functions).
    statics: HashSet<String>,
}

/// What a function's parameters and result are: the struct class of each, if any.
#[derive(Clone, Default)]
struct Sig {
    params: Vec<Option<String>>,
    ret: Option<String>,
    /// An `@inline` function whose body is `return new C(…)`: its parameters and the
    /// construction's values (its calls construct in place).
    construct: Option<(Vec<String>, Vec<Expr>)>,
}

/// The values of `return new C(…)` (or `return C(…)`), the whole body of `f`, for a struct `C`.
fn construction(f: &FunctionDecl, structs: &HashMap<String, Struct>) -> Option<Vec<Expr>> {
    if !f.annotations.iter().any(|a| a.name.name == "inline") {
        return None;
    }
    let [
        Stmt {
            kind:
                StmtKind::Return(ReturnStmt {
                    optional: false,
                    value: Some(e),
                }),
            ..
        },
    ] = f.body.statements.as_slice()
    else {
        return None;
    };
    let mut e = e;
    loop {
        match &e.kind {
            ExprKind::Paren(x)
            | ExprKind::Unary {
                op: UnaryOp::New,
                operand: x,
                ..
            } => e = x,
            ExprKind::Call { callee, args } if matches!(&callee.kind, ExprKind::Ident(n) if structs.contains_key(n)) =>
            {
                return Some(args.clone());
            }
            _ => return None,
        }
    }
}

/// An argument that may stand for its parameter wherever the body uses it.
fn simple(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Ident(_)
        | ExprKind::This
        | ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::Null => true,
        ExprKind::Index {
            target,
            index,
            optional: false,
        } => matches!(target.kind, ExprKind::Ident(_)) && matches!(index.kind, ExprKind::Number(_)),
        ExprKind::Paren(x) => simple(x),
        _ => false,
    }
}

/// Parameters → arguments.
struct Params<'a>(&'a HashMap<String, Expr>, HashMap<String, usize>);

impl VisitMut for Params<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &e.kind
            && let Some(a) = self.0.get(n)
        {
            *self.1.entry(n.clone()).or_default() += 1;
            *e = a.clone();
            return;
        }
        walk_expr(self, e);
    }
}

fn is_value(c: &ClassDecl) -> bool {
    c.annotations.iter().any(|a| a.name.name == "value")
}

fn instance_fields(c: &ClassDecl) -> Vec<(&Ident, &Option<TypeExpr>, &Option<Expr>)> {
    c.members
        .iter()
        .filter_map(|m| match &m.kind {
            MemberKind::Field { ty, name, init } if m.static_span.is_none() => {
                Some((name, ty, init))
            }
            _ => None,
        })
        .collect()
}

fn ident(name: &str, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Ident(name.to_string()),
        span,
    }
}

fn index(name: &str, i: usize, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Index {
            target: Box::new(ident(name, span)),
            index: Box::new(Expr {
                kind: ExprKind::Number(NumberLit {
                    raw: i.to_string(),
                    negative: false,
                    value: NumberValue::Integer(i as i64),
                }),
                span,
            }),
            optional: false,
        },
        span,
    }
}

fn named(t: &TypeExpr) -> Option<&str> {
    match &t.kind {
        TypeKind::Named(n) => Some(n),
        _ => None,
    }
}

/// The variable of field `f` of `base` (`this`: the method's parameters).
fn field_var(base: &str, f: &str) -> String {
    if base == "this" {
        format!("{THIS}__{f}")
    } else {
        format!("{base}__{f}")
    }
}

/// Lowers the multi-field value classes of `program`.
pub fn run(program: &mut Program) -> Vec<Error> {
    let mut errors = Vec::new();
    let mut structs: HashMap<String, Struct> = HashMap::new();
    for s in &program.statements {
        let StmtKind::Class(c) = &s.kind else {
            continue;
        };
        if !is_value(c) {
            continue;
        }
        let fields = instance_fields(c);
        if fields.len() < 2 {
            continue;
        }
        let name = &c.name.name;
        let mut ok = true;
        let mut list = Vec::new();
        for (f, ty, init) in fields {
            match (ty, init) {
                (Some(t), None) => list.push((f.name.clone(), t.clone())),
                _ => {
                    errors.push(Error::new(
                        format!("@value class {name}: each field typed, without initialiser"),
                        f.span,
                    ));
                    ok = false;
                }
            }
        }
        if !c.type_params.is_empty()
            || c.extends.is_some()
            || !c.implements.is_empty()
            || c.members
                .iter()
                .any(|m| matches!(m.kind, MemberKind::Constructor { .. }))
        {
            errors.push(Error::new(
                format!(
                    "@value class {name}: no type parameters, parent, interfaces or constructor"
                ),
                c.name.span,
            ));
            ok = false;
        }
        if ok {
            let methods = c
                .members
                .iter()
                .filter_map(|m| match &m.kind {
                    MemberKind::Method { name: n, .. } if m.static_span.is_none() => {
                        Some((n.name.clone(), format!("{name}_{}", n.name)))
                    }
                    _ => None,
                })
                .collect();
            let statics = c
                .members
                .iter()
                .filter(|m| m.static_span.is_some())
                .filter_map(|m| match &m.kind {
                    MemberKind::Field { name, .. } | MemberKind::Method { name, .. } => {
                        Some(name.name.clone())
                    }
                    _ => None,
                })
                .collect();
            structs.insert(
                name.clone(),
                Struct {
                    fields: list,
                    methods,
                    statics,
                },
            );
        }
    }
    if structs.is_empty() || !errors.is_empty() {
        return errors;
    }
    let is_struct = |t: &Option<TypeExpr>| {
        t.as_ref()
            .and_then(named)
            .filter(|n| structs.contains_key(*n))
            .map(str::to_string)
    };

    // 1. Instance methods → functions over the fields; the classes keep their statics.
    let mut methods_out: Vec<Stmt> = Vec::new();
    // Function → the struct its body is a method of.
    let mut receivers: HashMap<String, String> = HashMap::new();
    for s in &mut program.statements {
        let StmtKind::Class(c) = &mut s.kind else {
            continue;
        };
        let Some(st) = structs.get(&c.name.name) else {
            continue;
        };
        let class = c.name.name.clone();
        // What stays is a plain class of statics.
        c.annotations.retain(|a| a.name.name != "value");
        let members = std::mem::take(&mut c.members);
        for m in members {
            match m.kind {
                MemberKind::Method {
                    ret,
                    name,
                    params,
                    body,
                    ..
                } if m.static_span.is_none() => {
                    let fname = st.methods[&name.name].clone();
                    // An `@inline` method with a statement body is a block function: it may
                    // assign the fields, which are then the receiver's variables.
                    let inline: Vec<Annotation> = m
                        .annotations
                        .iter()
                        .filter(|a| a.name.name == "inline")
                        .cloned()
                        .collect();
                    // Expression `@inline` methods stay inlinable ([`crate::inline`]), with
                    // their types (`@inline("value")`: the fields' variables have them).
                    let block = !inline.is_empty()
                        && !matches!(
                            body.statements.as_slice(),
                            [Stmt {
                                kind: StmtKind::Return(ReturnStmt {
                                    optional: false,
                                    value: Some(_),
                                }),
                                ..
                            }]
                        );
                    let inline: Vec<Annotation> = if block {
                        inline
                    } else {
                        inline
                            .into_iter()
                            .map(|mut a| {
                                a.args = vec![AnnotationArg {
                                    name: None,
                                    value: Expr {
                                        kind: ExprKind::String(StringLit {
                                            value: "value".into(),
                                            raw: "\"value\"".into(),
                                        }),
                                        span: a.span,
                                    },
                                }];
                                a
                            })
                            .collect()
                    };
                    let mut all: Vec<Param> = st
                        .fields
                        .iter()
                        .map(|(f, t)| Param {
                            ty: (!block).then(|| t.clone()),
                            reference: None,
                            name: Ident {
                                name: field_var("this", f),
                                span: name.span,
                            },
                            default: None,
                            span: name.span,
                        })
                        .collect();
                    all.extend(params);
                    receivers.insert(fname.clone(), class.clone());
                    methods_out.push(Stmt {
                        kind: StmtKind::Function(Box::new(FunctionDecl {
                            annotations: inline,
                            name: Ident {
                                name: fname,
                                span: name.span,
                            },
                            type_params: Vec::new(),
                            params: all,
                            ret: ret.map(ReturnSpec::Type),
                            body,
                        })),
                        span: m.span,
                    });
                }
                MemberKind::Field { .. } if m.static_span.is_none() => {}
                _ => c.members.push(m),
            }
        }
    }
    program.statements.extend(methods_out);
    // Classes left without members go.
    program.statements.retain(|s| {
        !matches!(&s.kind, StmtKind::Class(c)
            if structs.contains_key(&c.name.name) && c.members.is_empty())
    });

    // 2. Signatures of the functions (and the methods made functions).
    let mut sigs: HashMap<String, Sig> = HashMap::new();
    for s in &program.statements {
        if let StmtKind::Function(f) = &s.kind {
            let mut params: Vec<Option<String>> =
                f.params.iter().map(|p| is_struct(&p.ty)).collect();
            if let Some(c) = receivers.get(&f.name.name) {
                for p in params.iter_mut().take(structs[c].fields.len()) {
                    *p = None;
                }
            }
            let ret = match &f.ret {
                Some(ReturnSpec::Type(t)) => is_struct(&Some(t.clone())),
                _ => None,
            };
            let construct = construction(f, &structs).map(|values| {
                (
                    f.params.iter().map(|p| p.name.name.clone()).collect(),
                    values,
                )
            });
            sigs.insert(
                f.name.name.clone(),
                Sig {
                    params,
                    ret,
                    construct,
                },
            );
        }
    }

    // 3. The bodies.
    let mut l = Lower {
        structs: &structs,
        sigs: &sigs,
        scopes: vec![HashMap::new()],
        receiver: None,
        ret: None,
        locals: HashSet::new(),
        mutating: false,
        temps: 0,
        pending: Vec::new(),
        errors: &mut errors,
    };
    let mut top = std::mem::take(&mut program.statements);
    // Struct globals (`global C X …`): struct variables of every function too.
    for s in &top {
        if let StmtKind::Global(g) = &s.kind
            && let Some(c) = g.ty.as_ref().and_then(|t| l.struct_type(t))
        {
            for i in &g.items {
                l.declare(&i.name.name, &c);
            }
        }
    }
    for s in &mut top {
        if let StmtKind::Function(f) = &mut s.kind {
            l.function(f, receivers.get(&f.name.name).cloned());
        }
    }
    l.receiver = None;
    l.ret = None;
    // The top level (the functions are done).
    l.list_with(&mut top, true);
    program.statements = top;
    errors
}

struct Lower<'a> {
    structs: &'a HashMap<String, Struct>,
    sigs: &'a HashMap<String, Sig>,
    /// Struct variables in scope: name → class.
    scopes: Vec<HashMap<String, String>>,
    /// In a method made function: its class (`this` and bare fields are the receiver's).
    receiver: Option<String>,
    /// The struct the current function returns.
    ret: Option<String>,
    /// Locals and parameters of the current function (they hide fields).
    locals: HashSet<String>,
    /// The current function is a block `@inline` method: it may assign the fields.
    mutating: bool,
    temps: usize,
    /// Temporaries the current statement uses, declared before it.
    pending: Vec<String>,
    errors: &'a mut Vec<Error>,
}

/// A value of a struct, by its form.
enum Value {
    /// `new C(args)`.
    New(Vec<Expr>),
    /// A struct variable (`this` included).
    Var(String),
    /// A call returning the fields' array.
    Call(Expr),
}

impl Lower<'_> {
    /// The struct class of variable `name` (an inner declaration of another type hides it).
    fn lookup(&self, name: &str) -> Option<&String> {
        self.scopes
            .iter()
            .rev()
            .find_map(|s| s.get(name))
            .filter(|c| !c.is_empty())
    }

    /// `name` declared with another type in the current scope.
    fn hide(&mut self, name: &str) {
        if let Some(s) = self.scopes.last_mut() {
            s.insert(name.to_string(), String::new());
        }
    }

    fn declare(&mut self, name: &str, class: &str) {
        if let Some(s) = self.scopes.last_mut() {
            s.insert(name.to_string(), class.to_string());
        }
    }

    fn fresh(&mut self) -> String {
        self.temps += 1;
        format!("{TEMP}{}", self.temps)
    }

    fn error(&mut self, message: &str, span: Span) {
        self.errors.push(Error::new(message.to_string(), span));
    }

    fn function(&mut self, f: &mut FunctionDecl, receiver: Option<String>) {
        let ret = match &f.ret {
            Some(ReturnSpec::Type(t)) => named(t).filter(|n| self.structs.contains_key(*n)),
            _ => None,
        }
        .map(str::to_string);
        if ret.is_some() {
            // The fields' array.
            f.ret = None;
        }
        let outer = (
            self.receiver.take(),
            self.ret.take(),
            std::mem::take(&mut self.locals),
        );
        let mutating = std::mem::replace(&mut self.mutating, crate::blocks::is_block(f));
        self.receiver = receiver;
        self.ret = ret;
        self.scopes.push(HashMap::new());
        let params = std::mem::take(&mut f.params);
        for p in params {
            self.locals.insert(p.name.name.clone());
            match p
                .ty
                .as_ref()
                .and_then(named)
                .and_then(|n| self.structs.get(n).map(|s| (n, s)))
            {
                Some((class, st)) => {
                    let class = class.to_string();
                    for (fname, t) in &st.fields {
                        f.params.push(Param {
                            ty: Some(t.clone()),
                            reference: None,
                            name: Ident {
                                name: field_var(&p.name.name, fname),
                                span: p.name.span,
                            },
                            default: None,
                            span: p.span,
                        });
                    }
                    self.declare(&p.name.name, &class);
                }
                None => {
                    self.hide(&p.name.name);
                    f.params.push(p);
                }
            }
        }
        self.list(&mut f.body.statements);
        self.scopes.pop();
        (self.receiver, self.ret, self.locals) = outer;
        self.mutating = mutating;
    }

    /// The struct class of `e`, if a value of one.
    fn class_of(&self, e: &Expr) -> Option<String> {
        match &e.kind {
            ExprKind::Paren(x) => self.class_of(x),
            ExprKind::Unary {
                op: UnaryOp::New,
                operand,
                ..
            } => self.class_of(operand),
            ExprKind::Call { callee, .. } => match &callee.kind {
                ExprKind::Ident(n) if self.structs.contains_key(n) => Some(n.clone()),
                // A bare method call in a method.
                ExprKind::Ident(n)
                    if !self.locals.contains(n)
                        && self
                            .receiver
                            .as_ref()
                            .is_some_and(|c| self.structs[c].methods.contains_key(n)) =>
                {
                    let c = self.receiver.as_ref()?;
                    let f = &self.structs[c].methods[n];
                    self.sigs.get(f).and_then(|s| s.ret.clone())
                }
                ExprKind::Ident(n) => self.sigs.get(n).and_then(|s| s.ret.clone()),
                ExprKind::Member { object, name, .. } => {
                    let c = self.class_of(object)?;
                    let f = self.structs[&c].methods.get(&name.name)?;
                    self.sigs.get(f).and_then(|s| s.ret.clone())
                }
                _ => None,
            },
            ExprKind::Ident(n) => self.lookup(n).cloned(),
            ExprKind::This => self.receiver.clone(),
            _ => None,
        }
    }

    /// `e` (a value of a struct) by its form.
    fn value(&self, e: Expr) -> Value {
        match e.kind {
            ExprKind::Paren(x) => self.value(*x),
            ExprKind::Unary {
                op: UnaryOp::New,
                operand,
                ..
            } => self.value(*operand),
            ExprKind::Call { ref callee, .. } if matches!(&callee.kind, ExprKind::Ident(n) if self.structs.contains_key(n)) =>
            {
                let ExprKind::Call { args, .. } = e.kind else {
                    unreachable!()
                };
                Value::New(args)
            }
            ExprKind::Call {
                ref callee,
                ref args,
            } if let ExprKind::Ident(f) = &callee.kind
                && let Some(c) = self.construction_at(f, args) =>
            {
                c
            }
            ExprKind::Ident(n) => Value::Var(n),
            ExprKind::This => Value::Var("this".into()),
            _ => Value::Call(e),
        }
    }

    /// `f(args)`, `f` an `@inline` function constructing a struct, as that construction with
    /// the arguments (each simple or used once, at most one not simple; else `None`: the call
    /// stays).
    fn construction_at(&self, f: &str, args: &[Expr]) -> Option<Value> {
        let (params, values) = self.sigs.get(f)?.construct.as_ref()?;
        if params.len() != args.len() || self.locals.contains(f) {
            return None;
        }
        let map: HashMap<String, Expr> = params.iter().cloned().zip(args.iter().cloned()).collect();
        let mut sub = Params(&map, HashMap::new());
        let mut out = values.clone();
        for v in &mut out {
            sub.visit_expr(v);
        }
        // (one argument evaluated where it lands at most: the order stays)
        let ok = params
            .iter()
            .zip(args)
            .all(|(p, a)| simple(a) || sub.1.get(p).copied().unwrap_or(0) == 1)
            && args.iter().filter(|a| !simple(a)).count() <= 1;
        ok.then_some(Value::New(out))
    }

    /// The field expressions of a construction or variable (`None` for a call).
    fn fields_of(&mut self, class: &str, v: Value, span: Span) -> Option<Vec<Expr>> {
        let st = &self.structs[class];
        match v {
            Value::New(args) => {
                if args.len() != st.fields.len() {
                    self.error(
                        &format!("new {class}(…) takes {} values", st.fields.len()),
                        span,
                    );
                    return None;
                }
                Some(args)
            }
            Value::Var(n) => Some(
                st.fields
                    .iter()
                    .map(|(f, _)| ident(&field_var(&n, f), span))
                    .collect(),
            ),
            Value::Call(_) => None,
        }
    }

    /// Statements for a struct variable `name` getting `value`: declarations when `declare`.
    fn bind(
        &mut self,
        class: &str,
        name: &str,
        value: Option<Expr>,
        declare: bool,
        span: Span,
    ) -> Vec<Stmt> {
        let fields = self.structs[class].fields.clone();
        let mut out = Vec::new();
        let field = |f: &str, t: &TypeExpr, init: Option<Expr>| -> Stmt {
            let v = field_var(name, f);
            if declare {
                Stmt {
                    kind: StmtKind::Var(VarDecl {
                        annotations: Vec::new(),
                        kind: DeclKind::Typed(t.clone()),
                        items: vec![VarItem {
                            name: Ident { name: v, span },
                            init,
                            span,
                        }],
                    }),
                    span,
                }
            } else {
                Stmt {
                    kind: StmtKind::Expr(Expr {
                        kind: ExprKind::Binary {
                            op: BinaryOp::Assign,
                            op_span: span,
                            left: Box::new(ident(&v, span)),
                            right: Box::new(init.unwrap_or(Expr {
                                kind: ExprKind::Null,
                                span,
                            })),
                        },
                        span,
                    }),
                    span,
                }
            }
        };
        let Some(value) = value else {
            for (f, t) in &fields {
                out.push(field(f, t, None));
            }
            return out;
        };
        match self.value(value) {
            // A call: its array through a temporary.
            Value::Call(call) => {
                let temp = self.fresh();
                out.push(temp_decl(&temp, call, span));
                for (i, (f, t)) in fields.iter().enumerate() {
                    out.push(field(f, t, Some(index(&temp, i, span))));
                }
            }
            v => {
                // Assigning values that may read the variable itself: through a temporary.
                let direct = match &v {
                    Value::New(_) => declare,
                    Value::Var(n) => n != name || declare,
                    Value::Call(_) => false,
                };
                let Some(values) = self.fields_of(class, v, span) else {
                    return out;
                };
                if direct {
                    for ((f, t), e) in fields.iter().zip(values) {
                        out.push(field(f, t, Some(e)));
                    }
                } else {
                    let temp = self.fresh();
                    out.push(temp_decl(
                        &temp,
                        Expr {
                            kind: ExprKind::Array(values),
                            span,
                        },
                        span,
                    ));
                    for (i, (f, t)) in fields.iter().enumerate() {
                        out.push(field(f, t, Some(index(&temp, i, span))));
                    }
                }
            }
        }
        out
    }

    /// A statement list: declarations, assignments and returns of struct values expanded,
    /// then each statement walked.
    fn list(&mut self, stmts: &mut Vec<Stmt>) {
        self.list_with(stmts, false);
    }

    /// [`Self::list`]; `skip_functions`: function declarations left as they are (done).
    fn list_with(&mut self, stmts: &mut Vec<Stmt>, skip_functions: bool) {
        let mut out = Vec::with_capacity(stmts.len());
        for s in std::mem::take(stmts) {
            if skip_functions && matches!(s.kind, StmtKind::Function(_)) {
                out.push(s);
                continue;
            }
            let outer = std::mem::take(&mut self.pending);
            for mut t in self.expand(s) {
                self.visit_stmt(&mut t);
                for temp in std::mem::take(&mut self.pending) {
                    out.push(temp_decl_empty(&temp, t.span));
                }
                out.push(t);
            }
            self.pending = outer;
        }
        *stmts = out;
    }

    fn struct_type(&self, t: &TypeExpr) -> Option<String> {
        named(t)
            .filter(|n| self.structs.contains_key(*n))
            .map(str::to_string)
    }

    fn expand(&mut self, s: Stmt) -> Vec<Stmt> {
        let span = s.span;
        match s.kind {
            // `global C X = new C(a, …)`: a global per field (`global T X__f = a`).
            StmtKind::Global(g) if g.ty.as_ref().and_then(|t| self.struct_type(t)).is_some() => {
                let c =
                    g.ty.as_ref()
                        .and_then(|t| self.struct_type(t))
                        .unwrap_or_default();
                let fields = self.structs[&c].fields.clone();
                let mut out = Vec::new();
                for item in g.items {
                    let values = match item.init {
                        None => vec![None; fields.len()],
                        Some(e) => match self.value(e) {
                            v @ Value::New(_) => match self.fields_of(&c, v, item.span) {
                                Some(vs) => vs.into_iter().map(Some).collect(),
                                None => continue,
                            },
                            _ => {
                                self.error(
                                    &format!(
                                        "a global of {c}: its value a construction `new {c}(…)`"
                                    ),
                                    item.span,
                                );
                                continue;
                            }
                        },
                    };
                    for ((f, t), init) in fields.iter().zip(values) {
                        out.push(Stmt {
                            kind: StmtKind::Global(GlobalDecl {
                                annotations: g.annotations.clone(),
                                ty: Some(t.clone()),
                                items: vec![VarItem {
                                    name: Ident {
                                        name: field_var(&item.name.name, f),
                                        span: item.name.span,
                                    },
                                    init,
                                    span: item.span,
                                }],
                            }),
                            span,
                        });
                    }
                }
                out
            }
            StmtKind::Var(d) => {
                let declared = match &d.kind {
                    DeclKind::Typed(t) => self.struct_type(t),
                    _ => None,
                };
                let untyped = matches!(d.kind, DeclKind::Var(_));
                let any = declared.is_some()
                    || (untyped
                        && d.items
                            .iter()
                            .any(|i| i.init.as_ref().and_then(|e| self.class_of(e)).is_some()));
                if !any {
                    for i in &d.items {
                        self.locals.insert(i.name.name.clone());
                        self.hide(&i.name.name);
                    }
                    return vec![Stmt {
                        kind: StmtKind::Var(d),
                        span,
                    }];
                }
                let mut out = Vec::new();
                for item in d.items {
                    let name = item.name.name.clone();
                    self.locals.insert(name.clone());
                    let given = item.init.as_ref().and_then(|e| self.class_of(e));
                    let class = declared.clone().or_else(|| given.clone());
                    match class {
                        Some(c) => {
                            if item.init.is_some() && given.as_ref() != Some(&c) {
                                self.error(&format!("not a value of {c}"), item.span);
                                continue;
                            }
                            let stmts = self.bind(&c, &name, item.init, true, item.span);
                            self.declare(&name, &c);
                            out.extend(stmts);
                        }
                        None => {
                            self.hide(&name);
                            out.push(Stmt {
                                kind: StmtKind::Var(VarDecl {
                                    annotations: d.annotations.clone(),
                                    kind: d.kind.clone(),
                                    items: vec![item],
                                }),
                                span,
                            });
                        }
                    }
                }
                out
            }
            StmtKind::Expr(Expr {
                kind:
                    ExprKind::Binary {
                        op: BinaryOp::Assign,
                        left,
                        right,
                        op_span,
                    },
                span: es,
            }) => {
                let target = match &left.kind {
                    ExprKind::Ident(n) => self.lookup(n).cloned().map(|c| (n.clone(), c)),
                    _ => None,
                };
                match target {
                    Some((n, c)) => {
                        if self.class_of(&right).as_ref() != Some(&c) {
                            self.error(&format!("not a value of {c}"), right.span);
                            return Vec::new();
                        }
                        self.bind(&c, &n, Some(*right), false, span)
                    }
                    None => vec![Stmt {
                        kind: StmtKind::Expr(Expr {
                            kind: ExprKind::Binary {
                                op: BinaryOp::Assign,
                                left,
                                right,
                                op_span,
                            },
                            span: es,
                        }),
                        span,
                    }],
                }
            }
            StmtKind::Return(ReturnStmt {
                optional: false,
                value: Some(e),
            }) if self.ret.is_some() => {
                let c = self.ret.clone().unwrap_or_default();
                if self.class_of(&e).as_ref() != Some(&c) {
                    self.error(&format!("not a value of {c}"), e.span);
                    return Vec::new();
                }
                let n = self.structs[&c].fields.len();
                let ret = |values: Vec<Expr>| Stmt {
                    kind: StmtKind::Return(ReturnStmt {
                        optional: false,
                        value: Some(Expr {
                            kind: ExprKind::Array(values),
                            span,
                        }),
                    }),
                    span,
                };
                match self.value(e) {
                    Value::Call(call) => {
                        let temp = self.fresh();
                        vec![
                            temp_decl(&temp, call, span),
                            ret((0..n).map(|i| index(&temp, i, span)).collect()),
                        ]
                    }
                    v => match self.fields_of(&c, v, span) {
                        Some(values) => vec![ret(values)],
                        None => Vec::new(),
                    },
                }
            }
            kind => vec![Stmt { kind, span }],
        }
    }

    /// The fields of a receiver or argument (a construction or a variable).
    fn operand_fields(&mut self, class: &str, e: Expr) -> Vec<Expr> {
        let span = e.span;
        match self.value(e) {
            // A call: `(t = call)[0], t[1], …`, `t` declared before the statement (the call
            // stays where it is evaluated).
            Value::Call(mut call) => {
                // Its own operands first.
                self.visit_expr(&mut call);
                let temp = self.fresh();
                self.pending.push(temp.clone());
                let n = self.structs[class].fields.len();
                let first = Expr {
                    kind: ExprKind::Index {
                        target: Box::new(Expr {
                            kind: ExprKind::Paren(Box::new(Expr {
                                kind: ExprKind::Binary {
                                    op: BinaryOp::Assign,
                                    op_span: span,
                                    left: Box::new(ident(&temp, span)),
                                    right: Box::new(call),
                                },
                                span,
                            })),
                            span,
                        }),
                        index: Box::new(Expr {
                            kind: ExprKind::Number(NumberLit {
                                raw: "0".into(),
                                negative: false,
                                value: NumberValue::Integer(0),
                            }),
                            span,
                        }),
                        optional: false,
                    },
                    span,
                };
                std::iter::once(first)
                    .chain((1..n).map(|i| index(&temp, i, span)))
                    .collect()
            }
            v => self.fields_of(class, v, span).unwrap_or_default(),
        }
    }

    /// `f(args)` with struct parameters: their fields instead.
    fn spread(&mut self, f: &str, args: Vec<Expr>) -> Vec<Expr> {
        let Some(sig) = self.sigs.get(f).cloned() else {
            return args;
        };
        let mut out = Vec::new();
        for (i, a) in args.into_iter().enumerate() {
            match sig.params.get(i).cloned().flatten() {
                Some(c) => {
                    if self.class_of(&a).as_ref() != Some(&c) {
                        self.error(&format!("not a value of {c}"), a.span);
                        continue;
                    }
                    let fields = self.operand_fields(&c, a);
                    out.extend(fields);
                }
                None => out.push(a),
            }
        }
        out
    }
}

impl VisitMut for Lower<'_> {
    fn visit_block(&mut self, b: &mut Block) {
        self.scopes.push(HashMap::new());
        self.list(&mut b.statements);
        self.scopes.pop();
    }

    fn visit_body(&mut self, b: &mut Body) {
        if let Body::Single(s) = b {
            let span = s.span;
            let one = std::mem::replace(
                s.as_mut(),
                Stmt {
                    kind: StmtKind::Empty,
                    span,
                },
            );
            *b = Body::Block(Block {
                statements: vec![one],
                span,
            });
        }
        walk_body(self, b);
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        if let MemberKind::Method { params, .. } | MemberKind::Constructor { params, .. } = &m.kind
        {
            for p in params {
                if p.ty.as_ref().and_then(|t| self.struct_type(t)).is_some() {
                    self.error(
                        "a parameter of a multi-field value class: in functions only",
                        p.span,
                    );
                }
            }
        }
        let outer = (
            self.receiver.take(),
            self.ret.take(),
            std::mem::take(&mut self.locals),
        );
        self.scopes.push(HashMap::new());
        walk_member(self, m);
        self.scopes.pop();
        (self.receiver, self.ret, self.locals) = outer;
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        let span = e.span;
        // A method assigning a field of its receiver.
        if let Some(c) = &self.receiver {
            let target = match &e.kind {
                ExprKind::Binary { op, left, .. } if op.is_assignment() => Some(&**left),
                ExprKind::Unary {
                    op: UnaryOp::PreInc | UnaryOp::PreDec,
                    operand,
                    ..
                }
                | ExprKind::Postfix { operand, .. } => Some(&**operand),
                _ => None,
            };
            let field = |n: &str| self.structs[c].fields.iter().any(|(f, _)| f == n);
            let assigns = match target.map(|t| &t.kind) {
                Some(ExprKind::Ident(n)) => !self.locals.contains(n) && field(n),
                Some(ExprKind::Member { object, name, .. }) => {
                    matches!(object.kind, ExprKind::This) && field(&name.name)
                }
                _ => false,
            };
            if assigns && !self.mutating {
                self.error(
                    "a method of a multi-field value class may not assign its fields (return a new value, or make it a block `@inline` method)",
                    span,
                );
            }
        }
        match &e.kind {
            ExprKind::Call { callee, .. } => {
                // `x.m(args)`, bare `m(args)` in a method: `C_m(fields, args)`.
                let method = match &callee.kind {
                    ExprKind::Member { object, name, .. } => self.class_of(object).and_then(|c| {
                        self.structs[&c]
                            .methods
                            .get(&name.name)
                            .map(|f| (c.clone(), f.clone(), Some((**object).clone())))
                    }),
                    ExprKind::Ident(n) if !self.locals.contains(n) => {
                        self.receiver.as_ref().and_then(|c| {
                            self.structs[c]
                                .methods
                                .get(n)
                                .map(|f| (c.clone(), f.clone(), None))
                        })
                    }
                    _ => None,
                };
                let ExprKind::Call { callee, args } =
                    std::mem::replace(&mut e.kind, ExprKind::Null)
                else {
                    unreachable!()
                };
                let (fname, mut all) = match method {
                    Some((c, f, object)) => {
                        let object = object.unwrap_or(Expr {
                            kind: ExprKind::This,
                            span,
                        });
                        let fields = self.operand_fields(&c, object);
                        (Some(f), fields)
                    }
                    None => (
                        match &callee.kind {
                            ExprKind::Ident(n) => Some(n.clone()),
                            _ => None,
                        },
                        Vec::new(),
                    ),
                };
                let call_callee = match &fname {
                    Some(f) if !all.is_empty() || self.sigs.contains_key(f) => {
                        Box::new(ident(f, callee.span))
                    }
                    _ => callee,
                };
                let rest = match &fname {
                    Some(f) => {
                        let mut full = std::mem::take(&mut all);
                        full.extend(args);
                        self.spread(f, full)
                    }
                    None => args,
                };
                e.kind = ExprKind::Call {
                    callee: call_callee,
                    args: rest,
                };
            }
            ExprKind::Member { object, name, .. } => {
                if let Some(c) = self.class_of(object)
                    && self.structs[&c].fields.iter().any(|(f, _)| *f == name.name)
                {
                    let f = name.name.clone();
                    match self.value((**object).clone()) {
                        Value::Var(n) => *e = ident(&field_var(&n, &f), span),
                        _ => self.error(&format!("a field of {c}: read it from a variable"), span),
                    }
                }
            }
            ExprKind::Ident(n) => {
                if let Some(c) = &self.receiver
                    && !self.locals.contains(n)
                    && self.structs[c].fields.iter().any(|(f, _)| f == n)
                {
                    *e = ident(&field_var("this", n), span);
                } else if let Some(c) = &self.receiver
                    && !self.locals.contains(n)
                    && self.structs[c].statics.contains(n)
                {
                    let n = n.clone();
                    *e = Expr {
                        kind: ExprKind::Member {
                            object: Box::new(ident(c, span)),
                            name: Ident { name: n, span },
                            optional: false,
                        },
                        span,
                    };
                    return;
                } else if let Some(c) = self.lookup(n) {
                    let c = c.clone();
                    self.error(
                        &format!(
                            "a value of {c} is declared, assigned, returned, passed to a {c}                              parameter, or used through its fields and methods"
                        ),
                        span,
                    );
                }
            }
            ExprKind::This if self.receiver.is_some() => self.error(
                "`this` of a multi-field value class: through its fields",
                span,
            ),
            ExprKind::Unary {
                op: UnaryOp::New, ..
            } if self.class_of(e).is_some() => self.error(
                "a construction of a multi-field value class out of place",
                span,
            ),
            ExprKind::Lambda(l)
                if l.params
                    .iter()
                    .any(|p| p.ty.as_ref().and_then(|t| self.struct_type(t)).is_some()) =>
            {
                self.error("a lambda parameter of a multi-field value class", span);
            }
            _ => {}
        }
        walk_expr(self, e);
    }
}

fn temp_decl_empty(temp: &str, span: Span) -> Stmt {
    Stmt {
        kind: StmtKind::Var(VarDecl {
            annotations: Vec::new(),
            kind: DeclKind::Var(span),
            items: vec![VarItem {
                name: Ident {
                    name: temp.to_string(),
                    span,
                },
                init: None,
                span,
            }],
        }),
        span,
    }
}

fn temp_decl(temp: &str, init: Expr, span: Span) -> Stmt {
    Stmt {
        kind: StmtKind::Var(VarDecl {
            annotations: Vec::new(),
            kind: DeclKind::Var(span),
            items: vec![VarItem {
                name: Ident {
                    name: temp.to_string(),
                    span,
                },
                init: Some(init),
                span,
            }],
        }),
        span,
    }
}
