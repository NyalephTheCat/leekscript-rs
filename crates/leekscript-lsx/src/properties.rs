//! Properties: accessors read and written like fields, and bit-packed fields.
//!
//! ```text
//! class Unit {
//!     integer life
//!     integer maxLife
//!     set life(v) { life = v < 0 ? 0 : v > maxLife ? maxLife : v }   // `life` here: the field
//!     get boolean alive() { return life > 0 }
//!     static get integer LIMIT() { return 8 }
//!     @packed("pos", 10) integer cell                               // bits 0..9 of `pos`
//!     @packed("pos", 6) integer mp                                  // bits 10..15
//! }
//! u.life -= 30        // u.set_life(u.life - 30)
//! if (u.alive) …      // u.get_alive()
//! u.mp = 4            // u.set_mp(4): pos = (pos & -64513) | (4 << 10)
//! ```
//!
//! - `get [T] p() {…}` / `set p(v) {…}` (static ones too) become methods `get_p` / `set_p`;
//!   `o.p` calls the getter, `o.p = e` the setter, `o.p op= e`, `o.p++` both (a field of the
//!   same name is read when there is no getter). Resolution is by `o`'s static type (or `C.p`
//!   for a static property); an unknown type leaves `o.p` a field access.
//! - A field may share the property's name: inside that property's own accessors, `p` and
//!   `this.p` are the field. Elsewhere, in the class too, the accessors are used.
//! - An assignment through a setter is a statement (its value is not one); a compound one
//!   evaluates its receiver twice, which must be a variable, `this`, or a simple member chain.
//! - `@packed("s", bits) integer p` stores `p` in `bits` bits of the integer field `s`
//!   (declared once, the first packed field at bit 0): a getter and a setter with shifts and a
//!   pre-negated mask. Values are unsigned and must fit (the setter does not mask them). At most
//!   64 bits per field; initialisers are integer literals.
//! - `get p` / `set p` without parameters or body are the default accessors: they read and
//!   write the field `p` directly (as a side without an accessor does), and say so.
//! - Getters of one `return` are inlined by the optimiser (and by the value classes, which also
//!   inline single-assignment setters: a `@value` class of packed fields is an integer).

use std::collections::{HashMap, HashSet};

use leekscript_analysis::{Analysis, Binding, NodeId, analyze_program};
use leekscript_syntax::ast::*;
use leekscript_syntax::{ParseOptions, Span, Version, parse};

use crate::compile::Error;
use crate::operators::{Classes, infer_locals, table};
use crate::visit::*;

/// Rounds of analysis and rewriting (`a.b.c` resolves `a.b` first).
const ROUNDS: usize = 8;

#[derive(Default, Clone)]
struct Prop {
    getter: Option<String>,
    setter: Option<String>,
    is_static: bool,
    /// A field of the same name.
    field: bool,
}

#[derive(Default)]
struct ClassProps {
    parent: Option<String>,
    props: HashMap<String, Prop>,
    /// Accessor method → its property.
    accessors: HashMap<String, String>,
}

fn has(annotations: &[Annotation], name: &str) -> bool {
    annotations.iter().any(|a| a.name.name == name)
}

fn member(object: Expr, name: &str, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Member {
            object: Box::new(object),
            name: Ident {
                name: name.to_string(),
                span,
            },
            optional: false,
        },
        span,
    }
}

/// `object.method(args)`, the method's name located at `name` (the property's name in the
/// source, for the editor).
fn call_at(object: Expr, method: &str, name: Span, args: Vec<Expr>, span: Span) -> Expr {
    let mut callee = member(object, method, span);
    if let ExprKind::Member { name: n, .. } = &mut callee.kind {
        n.span = name;
    }
    Expr {
        kind: ExprKind::Call {
            callee: Box::new(callee),
            args,
        },
        span,
    }
}

fn this(span: Span) -> Expr {
    Expr {
        kind: ExprKind::This,
        span,
    }
}

/// Runs the pass on `program` (spans in `source`).
pub fn run(program: &mut Program, source: &str) -> Vec<Error> {
    let mut errors = Vec::new();
    let any = program.statements.iter().any(|s| {
        matches!(&s.kind, StmtKind::Class(c) if c.members.iter().any(|m|
            has(&m.annotations, "get") || has(&m.annotations, "set") || has(&m.annotations, "packed")))
    });
    if !any {
        return errors;
    }
    let mut taken = crate::scalars::words(program);

    // 1. Packed fields → a storage field and accessors.
    for s in &mut program.statements {
        if let StmtKind::Class(c) = &mut s.kind {
            pack(c, &mut errors);
        }
    }
    if !errors.is_empty() {
        return errors;
    }

    // 2. Accessors → methods.
    let mut classes: HashMap<String, ClassProps> = HashMap::new();
    for s in &mut program.statements {
        let StmtKind::Class(c) = &mut s.kind else {
            continue;
        };
        defaults(c, &mut errors);
        let mut cp = ClassProps {
            parent: c.extends.as_ref().map(|p| p.name.clone()),
            ..ClassProps::default()
        };
        let fields: HashSet<String> = c
            .members
            .iter()
            .filter_map(|m| match &m.kind {
                MemberKind::Field { name, .. } => Some(name.name.clone()),
                _ => None,
            })
            .collect();
        let methods: HashSet<String> = c
            .members
            .iter()
            .filter_map(|m| match &m.kind {
                MemberKind::Method { name, .. }
                    if !has(&m.annotations, "get") && !has(&m.annotations, "set") =>
                {
                    Some(name.name.clone())
                }
                _ => None,
            })
            .collect();
        for m in &mut c.members {
            let get = has(&m.annotations, "get");
            if !get && !has(&m.annotations, "set") {
                continue;
            }
            let is_static = m.static_span.is_some();
            let MemberKind::Method {
                ret, name, params, ..
            } = &mut m.kind
            else {
                errors.push(Error::new("`get` / `set` declare methods", m.span));
                continue;
            };
            let p = name.name.clone();
            if methods.contains(&p) {
                errors.push(Error::new(
                    format!("{}.{p} is both a method and a property", c.name.name),
                    name.span,
                ));
                continue;
            }
            if get && !params.is_empty() {
                errors.push(Error::new(format!("getter {p}: no parameters"), name.span));
                continue;
            }
            if !get && (params.len() != 1 || ret.is_some()) {
                errors.push(Error::new(
                    format!("setter {p}: one parameter and no result type"),
                    name.span,
                ));
                continue;
            }
            let prop = cp.props.entry(p.clone()).or_default();
            prop.is_static = is_static;
            prop.field = fields.contains(&p);
            let slot = if get {
                &mut prop.getter
            } else {
                &mut prop.setter
            };
            if slot.is_some() {
                errors.push(Error::new(
                    format!(
                        "{}.{p}: two {}ters",
                        c.name.name,
                        if get { "get" } else { "set" }
                    ),
                    name.span,
                ));
                continue;
            }
            let mut f = format!("{}_{p}", if get { "get" } else { "set" });
            while !taken.insert(f.clone()) {
                f.push('_');
            }
            *slot = Some(f.clone());
            cp.accessors.insert(f.clone(), p);
            name.name = f;
            m.annotations
                .retain(|a| a.name.name != "get" && a.name.name != "set");
        }
        classes.insert(c.name.name.clone(), cp);
    }
    if !errors.is_empty() {
        return errors;
    }
    if classes.values().all(|c| c.props.is_empty()) {
        return errors;
    }

    // 3. Bare names of properties in methods → `this.p` / `C.p`.
    {
        let a = analyze_program(program, source, 5, false);
        let mut bare = Bare {
            a: &a,
            classes: &classes,
            class: String::new(),
            prop: None,
            callees: HashSet::new(),
        };
        walk_program(&mut bare, program);
    }

    // 4. Reads and writes, by static type.
    let (ops, _) = table(program);
    for _ in 0..ROUNDS {
        let a = analyze_program(program, source, 5, false);
        let locals = infer_locals(program, &a, &ops);
        let mut plan = Plan {
            classes: Classes {
                a: &a,
                locals: &locals,
                operators: &ops,
            },
            props: &classes,
            class: String::new(),
            prop: None,
            statements: HashSet::new(),
            skip: HashSet::new(),
            rewrites: HashMap::new(),
            errors: &mut errors,
        };
        walk_program(&mut plan, program);
        if plan.rewrites.is_empty() {
            break;
        }
        let rewrites = plan.rewrites;
        walk_program(&mut Apply { rewrites }, program);
        if !errors.is_empty() {
            break;
        }
    }
    errors
}

/// Bodiless accessors (`get p`, `set p`): the default ones, which read and write the field
/// `p` as if there were no accessor (no call). They state the property's plain side and go.
fn defaults(c: &mut ClassDecl, errors: &mut Vec<Error>) {
    let accessor = |m: &ClassMember| ["get", "set"].into_iter().find(|k| has(&m.annotations, k));
    let fields: HashSet<String> = c
        .members
        .iter()
        .filter(|m| accessor(m).is_none())
        .filter_map(|m| match &m.kind {
            MemberKind::Field { name, .. } => Some(name.name.clone()),
            _ => None,
        })
        .collect();
    let explicit: HashSet<(String, &str)> = c
        .members
        .iter()
        .filter_map(|m| match (&m.kind, accessor(m)) {
            (MemberKind::Method { name, .. }, Some(k)) => Some((name.name.clone(), k)),
            _ => None,
        })
        .collect();
    let mut seen = HashSet::new();
    c.members.retain(|m| {
        let (MemberKind::Field { ty, name, init }, Some(k)) = (&m.kind, accessor(m)) else {
            return true;
        };
        let p = &name.name;
        let problem = if ty.is_some() || init.is_some() {
            Some(format!(
                "bodiless {k}ter {p}: the property's name only (`{k} {p}`)"
            ))
        } else if !fields.contains(p) {
            Some(format!(
                "bodiless {k}ter {p}: no field {p} to {}",
                if k == "get" { "read" } else { "write" }
            ))
        } else if explicit.contains(&(p.clone(), k)) || !seen.insert((p.clone(), k)) {
            Some(format!("{p}: two {k}ters"))
        } else {
            None
        };
        if let Some(msg) = problem {
            errors.push(Error::new(msg, name.span));
        }
        false
    });
}

/// Literal argument `i` of an annotation.
fn arg(a: &Annotation, i: usize) -> Option<&ExprKind> {
    a.args.get(i).map(|x| &x.value.kind)
}

/// Expands the `@packed` fields of `c`.
fn pack(c: &mut ClassDecl, errors: &mut Vec<Error>) {
    if !c.members.iter().any(|m| has(&m.annotations, "packed")) {
        return;
    }
    let value = has(&c.annotations, "value");
    // Storage → (next bit, initial value).
    let mut storages: HashMap<String, (u32, i64)> = HashMap::new();
    let mut sources = Vec::new();
    let mut out = Vec::with_capacity(c.members.len());
    // Storage fields to insert: (index in `out`, name).
    let mut inserts: Vec<(usize, String, Span)> = Vec::new();
    for m in std::mem::take(&mut c.members) {
        let Some(a) = m.annotations.iter().find(|a| a.name.name == "packed") else {
            out.push(m);
            continue;
        };
        let (storage, bits) = match (arg(a, 0), arg(a, 1)) {
            (Some(ExprKind::String(s)), Some(ExprKind::Number(n))) => match n.value {
                NumberValue::Integer(b) if (1..=63).contains(&b) => (s.value.clone(), b as u32),
                _ => {
                    errors.push(Error::new("@packed: 1 to 63 bits", a.span));
                    continue;
                }
            },
            _ => {
                errors.push(Error::new(
                    "@packed(\"field\", bits): the storage field's name and a bit count",
                    a.span,
                ));
                continue;
            }
        };
        let MemberKind::Field { ty, name, init } = &m.kind else {
            errors.push(Error::new("@packed declares fields", m.span));
            continue;
        };
        if m.static_span.is_some()
            || ty
                .as_ref()
                .is_some_and(|t| !matches!(&t.kind, TypeKind::Named(n) if n == "integer"))
        {
            errors.push(Error::new(
                format!("@packed {}: an integer instance field", name.name),
                name.span,
            ));
            continue;
        }
        let initial = match init {
            None => 0,
            Some(Expr {
                kind:
                    ExprKind::Number(NumberLit {
                        value: NumberValue::Integer(v),
                        ..
                    }),
                ..
            }) if *v >= 0 && (bits == 63 || *v < 1i64 << bits) && !value => *v,
            Some(e) => {
                errors.push(Error::new(
                    format!(
                        "@packed {}: the initialiser must be an integer literal that fits{}",
                        name.name,
                        if value {
                            " (none in a @value class)"
                        } else {
                            ""
                        }
                    ),
                    e.span,
                ));
                continue;
            }
        };
        let entry = storages.entry(storage.clone()).or_insert_with(|| {
            inserts.push((out.len(), storage.clone(), name.span));
            (0, 0)
        });
        let off = entry.0;
        if off + bits > 64 {
            errors.push(Error::new(
                format!("@packed {}: more than 64 bits in {storage}", name.name),
                name.span,
            ));
            continue;
        }
        entry.0 += bits;
        entry.1 |= initial << off;
        let mask: i64 = ((1u64 << bits) - 1) as i64;
        let keep: i64 = !(((1u64 << bits) - 1) << off) as i64;
        let read = if off == 0 {
            format!("this.{storage} & {mask}")
        } else {
            format!("(this.{storage} >> {off}) & {mask}")
        };
        let write = if off == 0 {
            format!("this.{storage} = (this.{storage} & {keep}) | v")
        } else {
            format!("this.{storage} = (this.{storage} & {keep}) | (v << {off})")
        };
        let p = &name.name;
        sources.push((
            name.span,
            format!("get integer {p}() {{ return {read} }}\nset {p}(integer v) {{ {write} }}"),
        ));
    }
    // The storage fields, where their first packed field was.
    for (i, (at, storage, span)) in inserts.iter().enumerate() {
        let initial = storages[storage].1;
        let init = (!value).then(|| {
            crate::comptime::number(
                initial.to_string(),
                false,
                NumberValue::Integer(initial),
                *span,
            )
        });
        out.insert(
            at + i,
            ClassMember {
                annotations: Vec::new(),
                access: None,
                static_span: None,
                final_span: None,
                kind: MemberKind::Field {
                    ty: Some(TypeExpr {
                        kind: TypeKind::Named("integer".into()),
                        span: *span,
                    }),
                    name: Ident {
                        name: storage.clone(),
                        span: *span,
                    },
                    init,
                },
                span: *span,
            },
        );
    }
    for (span, src) in sources {
        let text = format!("class {} {{\n{src}\n}}", c.name.name);
        let options = ParseOptions {
            lsx: true,
            ..ParseOptions::new(Version::V5)
        };
        let p = parse(&text, &options);
        match p.program.statements.into_iter().next().map(|s| s.kind) {
            Some(StmtKind::Class(k)) if p.diagnostics.is_empty() => {
                let mut k = *k;
                let mut re = crate::derive::Respan(span);
                for m in &mut k.members {
                    re.visit_member(m);
                    m.span = span;
                    if let MemberKind::Method { name, .. } = &mut m.kind {
                        name.span = span;
                    }
                    for a in &mut m.annotations {
                        a.span = span;
                        a.name.span = span;
                    }
                }
                out.extend(k.members);
            }
            _ => errors.push(Error::new(
                format!("internal: packed accessors do not parse: {text}"),
                span,
            )),
        }
    }
    c.members = out;
}

/// The property `p` of class `c` or a parent.
fn find<'a>(classes: &'a HashMap<String, ClassProps>, c: &str, p: &str) -> Option<&'a Prop> {
    let mut cp = classes.get(c)?;
    for _ in 0..64 {
        if let Some(x) = cp.props.get(p) {
            return Some(x);
        }
        cp = classes.get(cp.parent.as_deref()?)?;
    }
    None
}

/// Bare property names in the methods of their class → `this.p` / `C.p`.
struct Bare<'a> {
    a: &'a Analysis,
    classes: &'a HashMap<String, ClassProps>,
    class: String,
    /// The property whose accessor this is.
    prop: Option<String>,
    callees: HashSet<NodeId>,
}

impl VisitMut for Bare<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Class(c) = &s.kind {
            let saved = std::mem::replace(&mut self.class, c.name.name.clone());
            walk_stmt(self, s);
            self.class = saved;
            return;
        }
        walk_stmt(self, s);
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        let prop = match &m.kind {
            MemberKind::Method { name, .. } => self
                .classes
                .get(&self.class)
                .and_then(|c| c.accessors.get(&name.name).cloned()),
            _ => None,
        };
        let saved = std::mem::replace(&mut self.prop, prop);
        walk_member(self, m);
        self.prop = saved;
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Call { callee, .. } = &e.kind {
            self.callees.insert(NodeId::of(&**callee));
        }
        let span = e.span;
        if let ExprKind::Ident(n) = &e.kind
            && !self.class.is_empty()
            && !self.callees.contains(&NodeId::of(e))
            && self.prop.as_deref() != Some(n.as_str())
            && let Some(p) = find(self.classes, &self.class, n)
        {
            let n = n.clone();
            let bound = self.a.bindings.get(&NodeId::of(e));
            let local = matches!(bound, Some(Binding::Local(_) | Binding::Global(_)));
            if !local {
                let object = if p.is_static {
                    Expr {
                        kind: ExprKind::Ident(self.class.clone()),
                        span,
                    }
                } else {
                    this(span)
                };
                *e = member(object, &n, span);
                return;
            }
        }
        walk_expr(self, e);
    }
}

enum Rewrite {
    /// `o.p` → `o.get()`.
    Get(String),
    /// `o.p = e` → `o.set(e)`.
    Set(String),
    /// `o.p op= e`, `o.p++` → `o.set(<o.p read> op e)`: setter, base operator, getter (or the
    /// field), and the operand (`None`: 1).
    Update(String, BinaryOp, Option<String>),
}

struct Plan<'a> {
    classes: Classes<'a>,
    props: &'a HashMap<String, ClassProps>,
    class: String,
    prop: Option<String>,
    statements: HashSet<NodeId>,
    /// Members not to read through a getter (callees, assignment targets).
    skip: HashSet<NodeId>,
    rewrites: HashMap<NodeId, Rewrite>,
    errors: &'a mut Vec<Error>,
}

impl Plan<'_> {
    /// The property `o.p` names, unless it is the field inside the property's own accessor.
    fn prop_of(&self, object: &Expr, p: &str) -> Option<Prop> {
        if matches!(object.kind, ExprKind::This) && self.prop.as_deref() == Some(p) {
            return None;
        }
        if let ExprKind::Ident(n) = &object.kind
            && matches!(
                self.classes.a.bindings.get(&NodeId::of(object)),
                Some(Binding::Class(_)) | None
            )
            && self.props.contains_key(n)
        {
            return find(self.props, n, p).filter(|x| x.is_static).cloned();
        }
        let c = self.classes.class_of(object)?;
        let name = &self.classes.a.classes.get(c)?.name;
        find(self.props, name, p).filter(|x| !x.is_static).cloned()
    }

    fn update(&mut self, e: &Expr, target: &Expr, op: BinaryOp) {
        let ExprKind::Member { object, name, .. } = &target.kind else {
            return;
        };
        let Some(p) = self.prop_of(object, &name.name) else {
            return;
        };
        self.skip.insert(NodeId::of(target));
        let Some(setter) = p.setter.clone() else {
            if !p.field {
                self.errors.push(Error::new(
                    format!("property {} has no setter", name.name),
                    name.span,
                ));
            }
            return;
        };
        if !self.statements.contains(&NodeId::of(e)) {
            self.errors.push(Error::new(
                format!(
                    "an assignment through the setter of {} is a statement",
                    name.name
                ),
                e.span,
            ));
            return;
        }
        if op != BinaryOp::Assign && !simple(object) {
            self.errors.push(Error::new(
                format!(
                    "`{}` is read and written: its receiver must be a variable, `this` or a simple member chain",
                    name.name
                ),
                object.span,
            ));
            return;
        }
        if op != BinaryOp::Assign && p.getter.is_none() && !p.field {
            self.errors.push(Error::new(
                format!("property {} has no getter", name.name),
                name.span,
            ));
            return;
        }
        let r = if op == BinaryOp::Assign {
            Rewrite::Set(setter)
        } else {
            Rewrite::Update(setter, op, p.getter.clone())
        };
        self.rewrites.insert(NodeId::of(e), r);
    }
}

/// A receiver that may be evaluated twice.
fn simple(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Ident(_) | ExprKind::This => true,
        ExprKind::Paren(x) => simple(x),
        ExprKind::Member { object, .. } => simple(object),
        _ => false,
    }
}

/// The base operator of a compound assignment.
fn base_op(op: BinaryOp) -> Option<BinaryOp> {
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
        ShrAssign => Shr,
        UShrAssign => UShr,
        BitAndAssign => BitAnd,
        BitOrAssign => BitOr,
        BitXorAssign => BitXor,
        _ => return None,
    })
}

impl VisitMut for Plan<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Expr(e) = &s.kind {
            self.statements.insert(NodeId::of(e));
        }
        if let StmtKind::Class(c) = &s.kind {
            let saved = std::mem::replace(&mut self.class, c.name.name.clone());
            walk_stmt(self, s);
            self.class = saved;
            return;
        }
        walk_stmt(self, s);
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        let prop = match &m.kind {
            MemberKind::Method { name, .. } => self
                .props
                .get(&self.class)
                .and_then(|c| c.accessors.get(&name.name).cloned()),
            _ => None,
        };
        let saved = std::mem::replace(&mut self.prop, prop);
        walk_member(self, m);
        self.prop = saved;
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        // Writes first: their targets are not reads.
        match &e.kind {
            ExprKind::Call { callee, .. } => {
                self.skip.insert(NodeId::of(&**callee));
            }
            ExprKind::Binary { op, left, .. } if op.is_assignment() => {
                let op = if *op == BinaryOp::Assign {
                    Some(BinaryOp::Assign)
                } else {
                    base_op(*op)
                };
                if let Some(op) = op {
                    self.update(e, left, op);
                }
            }
            ExprKind::Unary {
                op: op @ (UnaryOp::PreInc | UnaryOp::PreDec),
                operand,
                ..
            } => {
                let op = if *op == UnaryOp::PreInc {
                    BinaryOp::Add
                } else {
                    BinaryOp::Sub
                };
                self.update(e, operand, op);
            }
            ExprKind::Postfix {
                op: op @ (PostfixOp::Inc | PostfixOp::Dec),
                operand,
                ..
            } => {
                let op = if *op == PostfixOp::Inc {
                    BinaryOp::Add
                } else {
                    BinaryOp::Sub
                };
                self.update(e, operand, op);
            }
            _ => {}
        }
        walk_expr(self, e);
        let id = NodeId::of(e);
        if let ExprKind::Member {
            object,
            name,
            optional: false,
        } = &e.kind
            && !self.skip.contains(&id)
            && let Some(p) = self.prop_of(object, &name.name)
        {
            match p.getter {
                Some(g) => {
                    self.rewrites.insert(id, Rewrite::Get(g));
                }
                None if !p.field => self.errors.push(Error::new(
                    format!("property {} has no getter", name.name),
                    name.span,
                )),
                None => {}
            }
        }
    }
}

struct Apply {
    rewrites: HashMap<NodeId, Rewrite>,
}

impl VisitMut for Apply {
    fn visit_expr(&mut self, e: &mut Expr) {
        let r = self.rewrites.remove(&NodeId::of(e));
        walk_expr(self, e);
        let Some(r) = r else {
            return;
        };
        let span = e.span;
        let kind = std::mem::replace(&mut e.kind, ExprKind::Null);
        *e = match (r, kind) {
            (Rewrite::Get(g), ExprKind::Member { object, name, .. }) => {
                call_at(*object, &g, name.span, vec![], span)
            }
            (Rewrite::Set(s), ExprKind::Binary { left, right, .. }) => match left.kind {
                ExprKind::Member { object, name, .. } => {
                    call_at(*object, &s, name.span, vec![*right], span)
                }
                other => Expr { kind: other, span },
            },
            (Rewrite::Update(s, op, g), kind) => {
                let (target, operand) = match kind {
                    ExprKind::Binary { left, right, .. } => (*left, *right),
                    ExprKind::Unary { operand, .. } | ExprKind::Postfix { operand, .. } => (
                        *operand,
                        crate::comptime::number("1".into(), false, NumberValue::Integer(1), span),
                    ),
                    other => {
                        *e = Expr { kind: other, span };
                        return;
                    }
                };
                let ExprKind::Member { object, name, .. } = target.kind else {
                    return;
                };
                let read = match g {
                    Some(g) => call_at((*object).clone(), &g, name.span, vec![], span),
                    None => member((*object).clone(), &name.name, span),
                };
                let value = Expr {
                    kind: ExprKind::Binary {
                        op,
                        op_span: span,
                        left: Box::new(read),
                        right: Box::new(Expr {
                            kind: ExprKind::Paren(Box::new(operand)),
                            span,
                        }),
                    },
                    span,
                };
                call_at(*object, &s, name.span, vec![value], span)
            }
            (_, kind) => Expr { kind, span },
        };
    }
}
