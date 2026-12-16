//! Lowering: syntax tree + analysis → [`ir::Program`], with the static operation charges of
//! operations §2 attached at their charge sites.

use std::collections::HashMap;

use leekscript_analysis::{Analysis, Binding, Cast, FuncId, JavaShadow, NodeId, Type};
use leekscript_runtime::stdlib::{self, FnDef, Lookup};
use leekscript_runtime::value::BuiltinClass;
use leekscript_runtime::{LStr, Value, Visibility};
use leekscript_syntax::ast::{self, BinaryOp, ExprKind, StmtKind, UnaryOp};

use std::rc::Rc;

use leekscript_host::{ConstValue, FunctionLookup, HostFunction, ManifestIndex};
use leekscript_syntax::SourceMap;

use crate::ir::*;

/// Fixed cost of a `+`-like operator node.
fn op_cost(op: BinaryOp) -> i64 {
    use BinaryOp::*;
    match op {
        Mul | MulAssign => 2,
        Div | DivAssign | IntDiv | IntDivAssign | Mod | ModAssign => 5,
        Pow | PowAssign => 7,
        And | Or | Elvis => 0,
        UnmappedShl3 | UnmappedShl3Assign => 0,
        _ => 1,
    }
}

/// Classification of a function body for call elimination (operations §2.6.3).
#[derive(Debug, Clone)]
enum Elim {
    Empty,
    Constant(Value),
}

pub(crate) struct Lowerer<'a> {
    an: &'a Analysis,
    sources: &'a SourceMap,
    version: u32,
    strict: bool,
    host: Option<&'a ManifestIndex<'a>>,
    funcs: Vec<Option<Func>>,
    cur: FuncId,
    /// Every `return` of the function being lowered so far gives a value of exactly its
    /// declared return type.
    returns_fit: bool,
    class_ctx: Option<usize>,
    /// `static final` fields initialised by a literal.
    constants: HashMap<(usize, String), Value>,
    /// Eliminable named functions and static methods.
    elim: HashMap<FuncId, Elim>,
    /// String literals by content: one string object per content, like the reference's
    /// interned compile-time constants (string identity decides some equality charges).
    strings: std::cell::RefCell<HashMap<String, LStr>>,
    /// The variables declared by a `for … in` binding: untyped, they are never converted
    /// (oracle: strict mode does not give them their element's type at run time).
    foreach_vars: std::collections::HashSet<usize>,
}

impl<'a> Lowerer<'a> {
    pub(crate) fn new(
        an: &'a Analysis,
        sources: &'a SourceMap,
        version: u32,
        strict: bool,
        host: Option<&'a ManifestIndex<'a>>,
    ) -> Self {
        Lowerer {
            an,
            sources,
            version,
            strict,
            host,
            funcs: (0..an.funcs.len()).map(|_| None).collect(),
            cur: 0,
            returns_fit: true,
            class_ctx: None,
            constants: HashMap::new(),
            elim: HashMap::new(),
            strings: std::cell::RefCell::new(HashMap::new()),
            foreach_vars: std::collections::HashSet::new(),
        }
    }

    /// The interned string object of a literal.
    fn intern(&self, s: &str) -> LStr {
        self.strings
            .borrow_mut()
            .entry(s.to_owned())
            .or_insert_with(|| LStr::from(s))
            .clone()
    }

    /// [`literal_value`], with string literals interned.
    fn literal(&self, e: &ast::Expr) -> Option<Value> {
        match &e.kind {
            ExprKind::String(s) => Some(Value::Str(self.intern(&s.value))),
            _ => literal_value(e),
        }
    }

    fn v5(&self) -> bool {
        self.version >= 5
    }

    /// The host function of that name in this version.
    fn host_function(&self, name: &str) -> Option<&'a HostFunction> {
        match self.host?.function(name, self.version as u8) {
            FunctionLookup::Found(f) => Some(f),
            _ => None,
        }
    }

    /// A host function as a value.
    fn host_value(&self, name: &str) -> Option<Expr> {
        let f = self.host_function(name)?;
        Some(Expr::HostValue(Rc::new(HostFn {
            id: f.id,
            name: f.name.clone(),
            min: f.min(),
            max: f.max(),
            cost: f.cost,
        })))
    }

    /// The value of a language or host constant.
    fn constant(&self, name: &str) -> Value {
        if let Some(v) = stdlib::constant(name, self.version as u8) {
            return v;
        }
        match self.host.and_then(|h| h.constant(name, self.version as u8)) {
            Some(c) => match &c.value {
                ConstValue::Int(i) => Value::Int(*i),
                ConstValue::Real(r) => Value::Real(*r),
                ConstValue::String(s) => Value::from(s.as_str()),
            },
            None => Value::Null,
        }
    }

    /// Versions 1–3: legacy arrays, loose `==`.
    fn legacy(&self) -> bool {
        self.version < 4
    }

    fn v1(&self) -> bool {
        self.version == 1
    }

    /// Whether an expression yields a cell in v1 (a variable, a global or an element; not
    /// `@e`).
    fn is_cell_expr(&self, e: &ast::Expr) -> bool {
        match &e.kind {
            ExprKind::Paren(inner) => self.is_cell_expr(inner),
            ExprKind::Ident(_) => matches!(
                self.an.binding(e),
                Some(Binding::Local(_) | Binding::Global(_))
            ),
            ExprKind::Index { .. } => true,
            _ => false,
        }
    }

    /// The v1 value stored into a new cell (`var x = e`, globals): a copy when `e` is a
    /// cell, or a user-function call that returned a cell (legacy spec §4.2).
    fn v1_store(&self, e: &ast::Expr, x: Expr) -> Expr {
        if !self.v1() {
            return x;
        }
        let mut inner = e;
        while let ExprKind::Paren(i) = &inner.kind {
            inner = i;
        }
        if self.is_cell_expr(inner) {
            return Expr::Copy(Box::new(x));
        }
        if matches!(inner.kind, ExprKind::Call { .. }) {
            return Expr::CopyResult(Box::new(x));
        }
        x
    }

    /// v1 argument passed with its cell (variables and elements), for `@` parameters.
    fn v1_ref_arg(&mut self, a: &ast::Expr, x: Expr) -> Expr {
        if !self.v1() || !self.is_cell_expr(a) {
            return x;
        }
        let (p, _) = self.place(a);
        match p {
            Place::Invalid => x,
            p => Expr::RefArg(Box::new(p)),
        }
    }

    pub(crate) fn lower(mut self, program: &ast::Program) -> Program {
        let top: Vec<&ast::Stmt> = program
            .statements
            .iter()
            .map(|s| match &s.kind {
                StmtKind::Export(ast::ExportDecl::Decl(inner)) => &**inner,
                _ => s,
            })
            .collect();
        // Static final literal fields (and the constants of enums).
        for s in &top {
            if let StmtKind::Class(c) = &s.kind {
                let id = self.an.class_names[&c.name.name];
                if let Some(info) = &self.an.classes[id].enum_info {
                    for (name, v) in &info.constants {
                        let v = match v {
                            leekscript_analysis::EnumValue::Int(i) => Value::Int(*i),
                            leekscript_analysis::EnumValue::Str(s) => Value::Str(self.intern(s)),
                        };
                        self.constants.insert((id, name.clone()), v);
                    }
                }
                for m in &c.members {
                    if let ast::MemberKind::Field {
                        name,
                        init: Some(init),
                        ..
                    } = &m.kind
                        && m.static_span.is_some()
                        && m.final_span.is_some()
                        && let Some(v) = self.literal(init)
                    {
                        // The literal takes the declared type: `static final real R = 5` is
                        // `5.0` (oracle); other mismatches are left to the run-time conversion.
                        let declared = self.an.classes[id]
                            .static_fields
                            .iter()
                            .find(|f| f.name == name.name)
                            .and_then(|f| f.declared.clone())
                            .map(|t| t.without_null());
                        let v = match (declared, v) {
                            (None | Some(Type::Any), v) => Some(v),
                            (Some(Type::Real), Value::Int(i)) => Some(Value::Real(i as f64)),
                            (Some(Type::Int), Value::Real(r)) => {
                                Some(Value::Int(leekscript_runtime::convert::trunc(r)))
                            }
                            (Some(Type::Real), v @ Value::Real(_))
                            | (Some(Type::Int), v @ Value::Int(_))
                            | (Some(Type::Bool), v @ Value::Bool(_))
                            | (Some(Type::Str), v @ Value::Str(_)) => Some(v),
                            _ => None,
                        };
                        if let Some(v) = v {
                            self.constants.insert((id, name.name.clone()), v);
                        }
                    }
                }
            }
        }
        // Eliminable functions (v2+, legacy spec §5.6).
        for s in top.iter().filter(|_| self.version >= 2) {
            if let StmtKind::Function(f) = &s.kind
                && let Some(id) = self.an.func_of(&**f)
                && let Some(e) = self.classify(&f.params, &f.body, id)
            {
                self.elim.insert(id, e);
            }
            if let StmtKind::Class(c) = &s.kind {
                for m in &c.members {
                    if let ast::MemberKind::Method { params, body, .. } = &m.kind
                        && m.static_span.is_some()
                        && let Some(id) = self.an.func_of(m)
                        && let Some(e) = self.classify(params, body, id)
                    {
                        self.elim.insert(id, e);
                    }
                }
            }
        }
        let mut classes = Vec::new();
        for s in &top {
            if let StmtKind::Class(c) = &s.kind {
                classes.push(self.lower_class(c));
            }
        }
        for s in &top {
            if let StmtKind::Function(f) = &s.kind {
                self.lower_function(f);
            }
        }
        // Main block.
        self.cur = 0;
        self.class_ctx = None;
        let mut body = Vec::new();
        // v1–3 redefined function names start with their function (legacy spec §1.5.4).
        for (g, target) in &self.an.redefined {
            let value = match target {
                leekscript_analysis::Redefined::Function(f) => Expr::FuncValue(*f),
                leekscript_analysis::Redefined::System(n) => {
                    match stdlib::FUNCTIONS.iter().find(|d| d.name == n) {
                        Some(def) => Expr::SystemValue(def.name),
                        None => self.host_value(n).unwrap_or(Expr::Const(Value::Null)),
                    }
                }
            };
            body.push(Stmt::Expr(
                Expr::Assign(Box::new(Place::Global(*g, Conv::None)), Box::new(value)),
                0,
            ));
        }
        body.extend(self.main_body(&program.statements));
        self.funcs[0] = Some(Func {
            name: "main".into(),
            kind: FuncKind::Main,
            params: Vec::new(),
            slots: self.an.funcs[0].slots,
            body,
            ret: Conv::None,
            ret_default: Value::Null,
        });
        let global_defaults = self.global_defaults();
        // Class init contexts have no body.
        let funcs = self
            .funcs
            .into_iter()
            .enumerate()
            .map(|(i, f)| {
                f.unwrap_or_else(|| Func {
                    name: self.an.funcs[i].name.clone(),
                    kind: FuncKind::Method,
                    params: Vec::new(),
                    slots: self.an.funcs[i].slots,
                    body: Vec::new(),
                    ret: Conv::None,
                    ret_default: Value::Null,
                })
            })
            .collect();
        Program {
            funcs,
            classes,
            globals: self.an.globals.len(),
            global_defaults,
            files: self
                .sources
                .files()
                .iter()
                .map(|f| f.name.clone())
                .collect(),
        }
    }

    // -----------------------------------------------------------------------------------------
    // Call elimination (operations §2.6)

    fn classify(&self, params: &[ast::Param], body: &ast::Block, id: FuncId) -> Option<Elim> {
        if !params.iter().all(|p| {
            p.default
                .as_ref()
                .is_none_or(|d| self.fold_value(d).is_some())
        }) {
            return None;
        }
        let ret_any = !self.an.funcs[id].ret_declared;
        let ret = self.an.funcs[id].ret.clone();
        let stmts = &body.statements;
        // CONSTANT: a single `return <literal>` (possibly behind an always-true guard).
        let live: Vec<&ast::Stmt> = stmts.iter().filter(|s| !self.dead(s)).collect();
        let constant_return = |s: &ast::Stmt| -> Option<Value> {
            let r = match &s.kind {
                StmtKind::Return(r) => r,
                StmtKind::If(ifs) if self.fold_cond(&ifs.cond) == Some(true) => {
                    let inner = match &ifs.then_body {
                        ast::Body::Single(s) => &**s,
                        ast::Body::Block(b) if b.statements.len() == 1 => &b.statements[0],
                        _ => return None,
                    };
                    match &inner.kind {
                        StmtKind::Return(r) => r,
                        _ => return None,
                    }
                }
                _ => return None,
            };
            if r.optional {
                return None;
            }
            self.fold_value(r.value.as_ref()?)
        };
        let first_const = live.first().and_then(|s| constant_return(s));
        let single =
            live.len() == 1 || matches!(live.first().map(|s| &s.kind), Some(StmtKind::If(_)));
        if single && let Some(val) = first_const {
            let t = value_type(&val);
            let ok = ret_any || matches!(ret.accepts(&t, self.an), Cast::Equals | Cast::Upcast);
            if ok {
                return Some(Elim::Constant(val));
            }
            return None;
        }
        // EMPTY.
        for (i, s) in stmts.iter().enumerate() {
            if self.dead(s) {
                continue;
            }
            match &s.kind {
                StmtKind::Return(r) if r.value.is_none() && !r.optional => {
                    if ret_any && i == stmts.len() - 1 {
                        return Some(Elim::Empty);
                    }
                    return None;
                }
                StmtKind::If(ifs)
                    if self.fold_cond(&ifs.cond) == Some(true)
                        && body_is_bare_return(&ifs.then_body) =>
                {
                    return Some(Elim::Empty);
                }
                _ => return None,
            }
        }
        Some(Elim::Empty)
    }

    /// Whether a statement is dead after folding.
    fn dead(&self, s: &ast::Stmt) -> bool {
        match &s.kind {
            StmtKind::Empty => true,
            StmtKind::If(i) => self.dead_if(i),
            _ => false,
        }
    }

    fn dead_if(&self, i: &ast::IfStmt) -> bool {
        match self.fold_cond(&i.cond) {
            Some(false) => match &i.else_branch {
                None => true,
                Some(e) => match &e.kind {
                    ast::ElseKind::If(inner) => self.dead_if(inner),
                    ast::ElseKind::Else(b) => self.dead_body(b),
                },
            },
            Some(true) => self.dead_body(&i.then_body),
            None => {
                self.dead_body(&i.then_body)
                    && match &i.else_branch {
                        None => true,
                        Some(e) => match &e.kind {
                            ast::ElseKind::If(inner) => self.dead_if(inner),
                            ast::ElseKind::Else(b) => self.dead_body(b),
                        },
                    }
            }
        }
    }

    fn dead_body(&self, b: &ast::Body) -> bool {
        match b {
            ast::Body::Empty(_) => true,
            ast::Body::Single(s) => self.dead(s),
            ast::Body::Block(b) => b.statements.iter().all(|s| self.dead(s)),
        }
    }

    /// A literal or a foldable static final field.
    fn fold_value(&self, e: &ast::Expr) -> Option<Value> {
        if let Some(v) = self.literal(e) {
            return Some(v);
        }
        match &e.kind {
            ExprKind::Member { object, name, .. } => {
                // Oracle: a constant not visible here is read (and its error logged).
                if let Some(Binding::Class(c)) = self.an.binding(&**object) {
                    return self.visible_constant(*c, &name.name);
                }
                None
            }
            ExprKind::Ident(n) => match self.an.binding(e) {
                Some(Binding::StaticField(c, _)) => self.constants.get(&(*c, n.clone())).cloned(),
                _ => None,
            },
            ExprKind::Paren(inner) => self.fold_value(inner),
            _ => None,
        }
    }

    /// Constant condition folding (operations §2.6.2).
    fn fold_cond(&self, e: &ast::Expr) -> Option<bool> {
        match &e.kind {
            ExprKind::Paren(inner) => self.fold_cond(inner),
            ExprKind::Unary {
                op: UnaryOp::Not | UnaryOp::NotKeyword,
                operand,
                ..
            } => self.fold_cond(operand).map(|b| !b),
            ExprKind::Binary {
                op: BinaryOp::And,
                left,
                right,
                ..
            } => match self.fold_cond(left) {
                Some(false) => Some(false),
                Some(true) => self.fold_cond(right),
                None => None,
            },
            ExprKind::Binary {
                op: BinaryOp::Or,
                left,
                right,
                ..
            } => match self.fold_cond(left) {
                Some(true) => Some(true),
                Some(false) => self.fold_cond(right),
                None => None,
            },
            _ => match self.fold_value(e)? {
                Value::Bool(b) => Some(b),
                Value::Int(i) => Some(i != 0),
                Value::Real(r) => Some(r != 0.0),
                Value::Null => Some(false),
                _ => None,
            },
        }
    }

    /// Whether a call by name can be eliminated: returns the replacement value.
    fn eliminate(&self, f: FuncId, args: &[ast::Expr]) -> Option<Value> {
        let e = self.elim.get(&f)?;
        let info = &self.an.funcs[f];
        for (i, a) in args.iter().enumerate() {
            if !self.plain_arg(a) {
                return None;
            }
            if let Some(&p) = info.params.get(i)
                && let Some(d) = &self.an.vars[p].declared
            {
                let t = self.an.type_of(a);
                if !matches!(d.accepts(&t, self.an), Cast::Equals | Cast::Upcast) {
                    return None;
                }
            }
        }
        Some(match e {
            Elim::Constant(v) => v.clone(),
            Elim::Empty => default_of(&info.ret, self.v5()),
        })
    }

    fn plain_arg(&self, a: &ast::Expr) -> bool {
        if literal_value(a).is_some() {
            return true;
        }
        match &a.kind {
            ExprKind::Ident(_) => {
                matches!(
                    self.an.binding(a),
                    Some(Binding::Local(_) | Binding::Global(_) | Binding::Constant(_))
                ) || self.fold_value(a).is_some()
            }
            ExprKind::Member { object, name, .. } => {
                self.fold_value(a).is_some()
                    || match self.an.binding(&**object) {
                        // A readable static field (cost 0).
                        Some(Binding::Class(c)) => self.an.class_chain(*c).iter().any(|k| {
                            self.an.classes[*k]
                                .static_fields
                                .iter()
                                .any(|f| f.name == name.name && f.access == ast::Access::Public)
                        }),
                        _ => false,
                    }
            }
            _ => false,
        }
    }

    // -----------------------------------------------------------------------------------------
    // Declarations

    fn conv(&self, t: &Type) -> Conv {
        conv_of(t)
    }

    fn lower_class(&mut self, c: &ast::ClassDecl) -> Class {
        let id = self.an.class_names[&c.name.name];
        let info = &self.an.classes[id];
        self.class_ctx = Some(id);
        let mut fields = Vec::new();
        let mut static_fields = Vec::new();
        for m in &c.members {
            let vis = match m.access.map(|a| a.0) {
                Some(ast::Access::Private) => Visibility::Private,
                Some(ast::Access::Protected) => Visibility::Protected,
                _ => Visibility::Public,
            };
            match &m.kind {
                ast::MemberKind::Field { ty, name, init } => {
                    let is_static = m.static_span.is_some();
                    let list = if is_static {
                        &info.static_fields
                    } else {
                        &info.fields
                    };
                    if !list
                        .iter()
                        .any(|f| f.name == name.name && std::ptr::eq(&c.members[f.member], m))
                    {
                        continue;
                    }
                    let declared = list
                        .iter()
                        .find(|f| f.name == name.name)
                        .and_then(|f| f.declared.clone());
                    let _ = ty;
                    self.cur = if is_static {
                        info.static_init_func
                    } else {
                        info.init_func
                    };
                    let init_ir = init
                        .as_ref()
                        .map(|e| self.typed_value(e, declared.as_ref()).0);
                    let init_conv = match (&declared, init) {
                        (Some(t), Some(e)) => self.store_conv_expr(t, e),
                        (Some(t), None) => self.conv(t),
                        _ => Conv::None,
                    };
                    let default = match &declared {
                        // Oracle: a static `big_integer` defaults to 0, an instance one to null
                        // (v4).
                        Some(Type::Big) if !is_static && !self.v5() => Value::Null,
                        Some(t) => field_default(t, self.v5()),
                        None => Value::Null,
                    };
                    let def = FieldDef {
                        name: name.name.clone(),
                        init_conv,
                        // The reference checks a typed container's content where it compiles a
                        // store with the value's static type (`checked`), never at run time:
                        // the field's own conversion keeps none.
                        conv: declared
                            .as_ref()
                            .map_or(Conv::None, |t| strip_content(self.conv(t))),
                        content_conv: declared.as_ref().map_or(Conv::None, |t| self.conv(t)),
                        init: init_ir,
                        default,
                        visibility: vis,
                        is_final: m.final_span.is_some(),
                        constant: self.constants.get(&(id, name.name.clone())).cloned(),
                    };
                    if is_static {
                        static_fields.push(def);
                    } else {
                        fields.push(def);
                    }
                }
                ast::MemberKind::Method { params, body, .. } => {
                    if let Some(f) = self.an.func_of(m) {
                        self.lower_body(f, params, &body.statements, FuncKind::Method);
                    }
                }
                ast::MemberKind::Constructor { params, body } => {
                    if let Some(f) = self.an.func_of(m) {
                        self.lower_body(f, params, &body.statements, FuncKind::Method);
                    }
                }
            }
        }
        if let Some(info) = &info.enum_info {
            for (name, _) in &info.constants {
                let v = self
                    .constants
                    .get(&(id, name.clone()))
                    .cloned()
                    .unwrap_or_default();
                static_fields.push(FieldDef {
                    name: name.clone(),
                    init_conv: Conv::None,
                    conv: Conv::None,
                    content_conv: Conv::None,
                    init: Some(Expr::Const(v.clone())),
                    default: v.clone(),
                    visibility: Visibility::Public,
                    is_final: true,
                    constant: Some(v),
                });
            }
        }
        self.class_ctx = None;
        let vis = |a: ast::Access| match a {
            ast::Access::Private => Visibility::Private,
            ast::Access::Protected => Visibility::Protected,
            ast::Access::Public => Visibility::Public,
        };
        let legacy = self.legacy();
        let methods = |list: &[leekscript_analysis::MethodInfo]| {
            let mut out: Vec<MethodDef> = Vec::new();
            for m in list {
                let def = MethodDef {
                    name: m.name.clone(),
                    min: m.min,
                    max: m.max,
                    func: m.func,
                    visibility: vis(m.access),
                };
                // Oracle: in v2–3 a later declaration with the same name and arity replaces
                // the earlier one.
                if legacy
                    && let Some(prev) = out
                        .iter_mut()
                        .find(|p| p.name == def.name && p.min == def.min && p.max == def.max)
                {
                    *prev = def;
                    continue;
                }
                out.push(def);
            }
            out
        };
        Class {
            name: info.name.clone(),
            parent: info.parent,
            fields,
            static_fields,
            methods: methods(&info.methods),
            static_methods: methods(&info.static_methods),
            constructors: methods(&info.constructors),
        }
    }

    fn lower_function(&mut self, f: &ast::FunctionDecl) {
        if let Some(id) = self.an.func_of(f) {
            self.class_ctx = None;
            self.lower_body(id, &f.params, &f.body.statements, FuncKind::Named);
        }
    }

    fn lower_body(
        &mut self,
        id: FuncId,
        params: &[ast::Param],
        body: &[ast::Stmt],
        kind: FuncKind,
    ) {
        let saved = self.cur;
        self.cur = id;
        let mut ps = Vec::new();
        for p in params {
            let Some(v) = self.an.decl(p) else { continue };
            let var = &self.an.vars[v];
            let default = p.default.as_ref().map(|d| self.expr(d));
            let conv = strip_content(var.declared.as_ref().map_or(Conv::None, |t| self.conv(t)));
            // A literal `null` default makes a number or boolean parameter untyped at run
            // time (oracle); a container one still converts its arguments.
            let conv = match conv {
                Conv::Int(_) | Conv::Real(_) | Conv::Bool(_) | Conv::Big(_)
                    if p.default.as_ref().is_some_and(is_null_literal) =>
                {
                    Conv::None
                }
                c => c,
            };
            ps.push(Param {
                slot: var.slot,
                boxed: var.captured,
                conv,
                default,
                copy: kind == FuncKind::Named
                    && p.reference.is_some()
                    && !var.captured
                    && !self.v1(),
                by_ref: p.reference.is_some(),
            });
        }
        let saved_fit = std::mem::replace(&mut self.returns_fit, true);
        let body = self.stmts(body);
        let fit = std::mem::replace(&mut self.returns_fit, saved_fit);
        let info = &self.an.funcs[id];
        let (ret, ret_default) = if info.ret_declared {
            (
                // Oracle (TestFunction.java:251, bcc97d9): an anonymous function whose
                // returns are all statically of its return type converts none of them (a
                // typed function element's result is returned as is).
                if kind == FuncKind::Lambda && fit {
                    Conv::None
                } else {
                    strip_content(self.conv(&info.ret))
                },
                default_of(&info.ret, self.v5()),
            )
        } else {
            (Conv::None, Value::Null)
        };
        self.funcs[id] = Some(Func {
            name: info.name.clone(),
            kind,
            params: ps,
            slots: info.slots,
            body,
            ret,
            ret_default,
        });
        self.cur = saved;
    }

    // -----------------------------------------------------------------------------------------
    // Statements

    fn main_body(&mut self, stmts: &[ast::Stmt]) -> Vec<Stmt> {
        let mut out = Vec::new();
        let n = stmts.len();
        for (i, s) in stmts.iter().enumerate() {
            if i + 1 == n
                && let StmtKind::Expr(e) = &s.kind
            {
                self.line(s, &mut out);
                let (x, c) = self.expr(e);
                out.push(Stmt::Result(x, c));
                continue;
            }
            self.stmt(s, &mut out);
        }
        out
    }

    fn stmts(&mut self, stmts: &[ast::Stmt]) -> Vec<Stmt> {
        let mut out = Vec::new();
        for s in stmts {
            self.stmt(s, &mut out);
        }
        out
    }

    fn body(&mut self, b: &ast::Body) -> Vec<Stmt> {
        match b {
            ast::Body::Block(b) => self.stmts(&b.statements),
            ast::Body::Single(s) => {
                let mut out = Vec::new();
                self.stmt(s, &mut out);
                out
            }
            ast::Body::Empty(_) => Vec::new(),
        }
    }

    /// A condition with its charge: `P(c, cost(c) + extra)`, v5 free top-level negation.
    fn condition(&mut self, c: &ast::Expr, extra: i64) -> Expr {
        let (x, mut cost) = self.expr(c);
        if self.v5() && is_not(c) {
            cost -= 1;
        }
        Expr::Charge(Box::new(x), cost + extra)
    }

    /// The position marker of a statement (traces).
    fn line(&self, s: &ast::Stmt, out: &mut Vec<Stmt>) {
        let loc = self.sources.locate(s.span.start as usize);
        out.push(Stmt::Line(loc.file as u32, loc.pos.line));
    }

    fn stmt(&mut self, s: &ast::Stmt, out: &mut Vec<Stmt>) {
        if !matches!(
            s.kind,
            StmtKind::Empty
                | StmtKind::Function(_)
                | StmtKind::Class(_)
                | StmtKind::Include(_)
                | StmtKind::Import(_)
                | StmtKind::Package(_)
                | StmtKind::Depends(_)
        ) {
            self.line(s, out);
        }
        match &s.kind {
            StmtKind::Empty
            | StmtKind::Function(_)
            | StmtKind::Class(_)
            | StmtKind::Include(_)
            | StmtKind::Import(_)
            | StmtKind::Package(_)
            | StmtKind::Depends(_) => {}
            StmtKind::Export(e) => {
                if let ast::ExportDecl::Decl(inner) = e {
                    // v5 module variables are lowered like globals.
                    if let StmtKind::Var(v) = &inner.kind
                        && v.items.iter().all(|i| {
                            self.an
                                .global_decls
                                .contains_key(&leekscript_analysis::NodeId::of(i))
                        })
                    {
                        for item in &v.items {
                            let gid = self.an.global_decls[&leekscript_analysis::NodeId::of(item)];
                            let (init, cost) = match &item.init {
                                Some(e) => {
                                    let (x, c) = self.expr(e);
                                    (Some(x), c)
                                }
                                None => (None, 0),
                            };
                            out.push(Stmt::Global {
                                index: gid,
                                init,
                                conv: self.global_conv(gid),
                                cost,
                            });
                        }
                        return;
                    }
                    self.stmt(inner, out);
                }
            }
            StmtKind::Expr(e) => {
                if is_eliminable_statement(e) {
                    return;
                }
                // Static methods eliminated in statement position.
                if let ExprKind::Call { callee, args } = &e.kind
                    && let ExprKind::Member { object, name, .. } = &callee.kind
                    && let Some(Binding::Class(c)) = self.an.binding(&**object)
                    && let Some(m) = self.an.classes[*c]
                        .static_methods
                        .iter()
                        .find(|m| m.name == name.name && m.min <= args.len() && args.len() <= m.max)
                    && self.eliminate(m.func, args).is_some()
                {
                    return;
                }
                let (x, c) = self.expr(e);
                out.push(Stmt::Expr(x, c));
            }
            StmtKind::Var(v) => {
                for item in &v.items {
                    let Some(id) = self.an.decl(item) else {
                        continue;
                    };
                    let var = &self.an.vars[id];
                    let mut conv = self.var_conv(id);
                    let declared = var.declared.clone();
                    let default = var
                        .declared
                        .as_ref()
                        .map_or(Value::Null, |t| default_of(t, self.v5()));
                    let (init, cost) = match &item.init {
                        Some(e) => {
                            let (x, c) = self.typed_value(e, declared.as_ref());
                            // A strict-mode variable typed by its initialiser takes it as
                            // it is (`null` included).
                            conv = match &declared {
                                Some(d) => self.slot_conv(d, e),
                                None => nullable_container(conv),
                            };
                            // Oracle: v1 does not convert a declaration's initial value; nor
                            // does v2–4 for a captured `real` (bcc97d9).
                            if self.v1()
                                || (var.captured && !self.v5() && matches!(conv, Conv::Real(_)))
                            {
                                conv = Conv::None;
                            }
                            (Some(self.v1_store(e, x)), c)
                        }
                        None => (None, 0),
                    };
                    let cost = if var.captured {
                        if init.is_some() { cost } else { 0 }
                    } else {
                        1 + cost
                    };
                    // `var y = @x` (x a local): the cell is not charged.
                    let box_charge = !item.init.as_ref().is_some_and(|e| {
                        matches!(&e.kind, ExprKind::Unary { op: UnaryOp::Ref, operand, .. }
                            if matches!(self.an.binding(&**operand), Some(Binding::Local(_))))
                    });
                    out.push(Stmt::Decl {
                        slot: var.slot,
                        boxed: var.captured,
                        init,
                        conv,
                        default,
                        cost,
                        box_charge,
                    });
                }
            }
            StmtKind::Global(g) => {
                for item in &g.items {
                    let Some(&gid) = self
                        .an
                        .global_decls
                        .get(&leekscript_analysis::NodeId::of(item))
                    else {
                        continue;
                    };
                    let info = &self.an.globals[gid];
                    let mut conv = self.global_conv(gid);
                    let declared = info.declared.clone();
                    let (init, cost) = match &item.init {
                        Some(e) => {
                            let (x, c) = self.typed_value(e, declared.as_ref());
                            if let Some(d) = &declared {
                                conv = self.slot_conv(d, e);
                            }
                            (Some(self.v1_store(e, x)), c)
                        }
                        None => (None, 0),
                    };
                    out.push(Stmt::Global {
                        index: gid,
                        init,
                        conv,
                        cost,
                    });
                }
            }
            StmtKind::Return(r) => {
                let info = &self.an.funcs[self.cur];
                let ret = info.ret_declared.then(|| info.ret.clone());
                if let Some(t) = &ret {
                    let exact = r.value.as_ref().is_some_and(|e| {
                        let vt = self.an.type_of(e);
                        // Same type, or a widening that changes no value (not to a
                        // number type).
                        !vt.is_any()
                            && match t.accepts(&vt, self.an) {
                                Cast::Equals => true,
                                Cast::Upcast => {
                                    !matches!(t.without_null(), Type::Real | Type::Big | Type::Int)
                                }
                                _ => false,
                            }
                    });
                    if !exact || r.optional {
                        self.returns_fit = false;
                    }
                }
                let (x, c) = match &r.value {
                    Some(e) => {
                        let (x, c) = self.typed_value(e, ret.as_ref());
                        let x = match &ret {
                            Some(t) if !self.v1() => match self.checked(x, t, e, None) {
                                // `return?` returns no `null`.
                                Expr::Cast(x, conv) if r.optional => {
                                    Expr::Cast(x, nullable_container(conv))
                                }
                                x => x,
                            },
                            _ => x,
                        };
                        // Legacy spec §4.4: v1 `return <cell>` returns the cell.
                        let x = if self.v1() && ret.is_none() && self.is_cell_expr(e) {
                            Expr::CellReturn(Box::new(x))
                        } else if self.v1() && ret.is_none() && is_call(e) {
                            Expr::PassReturn(Box::new(x))
                        } else {
                            x
                        };
                        (Some(x), c)
                    }
                    None => (None, 0),
                };
                if r.optional {
                    out.push(Stmt::ReturnOpt(x, c));
                } else {
                    out.push(Stmt::Return(x, c));
                }
            }
            StmtKind::Break => out.push(Stmt::Break),
            StmtKind::Continue => out.push(Stmt::Continue),
            StmtKind::If(i) => self.if_stmt(i, out),
            StmtKind::While(w) => {
                let c = self.condition(&w.cond, 0);
                let body = self.body(&w.body);
                out.push(Stmt::While(c, body));
            }
            StmtKind::DoWhile(d) => {
                let body = self.body(&d.body);
                let c = self.condition(&d.cond, 0);
                out.push(Stmt::DoWhile(body, c));
            }
            StmtKind::For(f) => {
                let mut init = Vec::new();
                let (ix, ic) = self.expr(&f.init);
                match &f.binding.decl {
                    ast::ForDecl::None => {
                        let place = self.binding_place(&f.binding);
                        init.push(Stmt::Expr(
                            Expr::Assign(Box::new(place), Box::new(ix)),
                            1 + ic,
                        ));
                    }
                    _ => {
                        if let Some(id) = self.an.decl(&f.binding) {
                            let var = &self.an.vars[id];
                            let conv = var.declared.as_ref().map_or(Conv::None, |t| self.conv(t));
                            init.push(Stmt::Decl {
                                slot: var.slot,
                                boxed: var.captured,
                                init: Some(ix),
                                conv,
                                default: Value::Null,
                                cost: if var.captured { ic } else { 1 + ic },
                                box_charge: true,
                            });
                        }
                    }
                }
                let cond = self.condition(&f.cond, 0);
                let (incr, icost) = self.expr(&f.incr);
                let body = self.body(&f.body);
                out.push(Stmt::For {
                    init,
                    cond,
                    incr: Expr::Charge(Box::new(incr), icost),
                    body,
                });
            }
            StmtKind::ForIn(f) => {
                let (it, cost) = self.expr(&f.iterable);
                for b in f.key.iter().chain(std::iter::once(&f.value)) {
                    if let Some(v) = self.an.decl(b) {
                        self.foreach_vars.insert(v);
                    }
                }
                let mut decl_cost = 0;
                let mut fresh = Vec::new();
                let key = f.key.as_ref().map(|k| {
                    if !matches!(k.decl, ast::ForDecl::None) {
                        decl_cost += 1;
                        if let Some(id) = self.an.decl(k)
                            && self.an.vars[id].captured
                        {
                            fresh.push(self.an.vars[id].slot);
                        }
                    }
                    self.binding_place(k)
                });
                if f.key.is_none() || !matches!(f.value.decl, ast::ForDecl::None) {
                    decl_cost += 1;
                }
                if !matches!(f.value.decl, ast::ForDecl::None)
                    && let Some(id) = self.an.decl(&f.value)
                    && self.an.vars[id].captured
                {
                    fresh.push(self.an.vars[id].slot);
                }
                let value = self.binding_place(&f.value);
                // Legacy spec §7.1: v1 loop variables are cells (+1 per element each, unless
                // declared `@`; a captured `@` key still pays).
                let mut elem_cost = 1;
                if self.v1() {
                    if f.value.reference.is_none() {
                        elem_cost += 1;
                    }
                    if let Some(k) = &key {
                        let captured = matches!(k, Place::Boxed(..) | Place::Capture(..));
                        let by_ref = f.key.as_ref().is_some_and(|k| k.reference.is_some());
                        if !by_ref || captured {
                            elem_cost += 1;
                        }
                    }
                }
                let body = self.body(&f.body);
                out.push(Stmt::ForIn {
                    key,
                    value,
                    iterable: Expr::Charge(Box::new(it), cost),
                    decl_cost,
                    fresh_boxes: fresh,
                    elem_cost,
                    body,
                });
            }
            StmtKind::ForIt(f) => {
                let (it, cost) = self.expr(&f.iterable);
                let v = self
                    .an
                    .it_vars
                    .get(&leekscript_analysis::NodeId::of(f))
                    .copied();
                let (value, fresh) = match v {
                    Some(v) => {
                        let var = &self.an.vars[v];
                        let fresh = if var.captured {
                            vec![var.slot]
                        } else {
                            Vec::new()
                        };
                        (self.var_place(v, Conv::None), fresh)
                    }
                    None => (Place::Invalid, Vec::new()),
                };
                let body = self.body(&f.body);
                out.push(Stmt::ForIn {
                    key: None,
                    value,
                    iterable: Expr::Charge(Box::new(it), cost),
                    decl_cost: 1,
                    fresh_boxes: fresh,
                    elem_cost: 1,
                    body,
                });
            }
            StmtKind::Switch(sw) => self.switch(sw, out),
            StmtKind::Block(b) => {
                let body = self.stmts(&b.statements);
                out.push(Stmt::Block(body));
            }
        }
    }

    fn if_stmt(&mut self, i: &ast::IfStmt, out: &mut Vec<Stmt>) {
        match self.fold_cond(&i.cond) {
            Some(true) => {
                let body = self.body(&i.then_body);
                out.push(Stmt::Block(body));
            }
            Some(false) => {
                if let Some(e) = &i.else_branch {
                    match &e.kind {
                        ast::ElseKind::If(inner) => self.if_stmt(inner, out),
                        ast::ElseKind::Else(b) => {
                            let body = self.body(b);
                            out.push(Stmt::Block(body));
                        }
                    }
                }
            }
            None => {
                let c = self.condition(&i.cond, 1);
                let then = self.body(&i.then_body);
                let mut otherwise = Vec::new();
                if let Some(e) = &i.else_branch {
                    match &e.kind {
                        ast::ElseKind::If(inner) => self.if_stmt(inner, &mut otherwise),
                        ast::ElseKind::Else(b) => otherwise = self.body(b),
                    }
                }
                out.push(Stmt::If(c, then, otherwise));
            }
        }
    }

    fn switch(&mut self, sw: &ast::SwitchStmt, out: &mut Vec<Stmt>) {
        let (subject, subject_cost) = self.expr(&sw.subject);
        let st = self.an.type_of(&sw.subject);
        let mut clauses = Vec::new();
        let mut ints: Vec<(i64, usize)> = Vec::new();
        let mut strs: Vec<(String, usize)> = Vec::new();
        let mut all_int = true;
        let mut all_str = true;
        let mut n_labels = 0;
        let mut defaults = 0;
        for (ci, c) in sw.clauses.iter().enumerate() {
            let mut labels = Vec::new();
            let mut test_cost = 0;
            let mut is_default = false;
            // Labels sharing a clause with `default` never select it by themselves.
            let with_default = c
                .labels
                .iter()
                .any(|l| matches!(l, ast::SwitchLabel::Default(_)));
            for l in &c.labels {
                match l {
                    ast::SwitchLabel::Default(_) => {
                        is_default = true;
                        defaults += 1;
                    }
                    ast::SwitchLabel::Case(_) if with_default => {}
                    ast::SwitchLabel::Case(e) => {
                        n_labels += 1;
                        let (x, cost) = self.expr(e);
                        test_cost += 1 + cost;
                        match int_label(e) {
                            Some(i) if i >= i32::MIN as i64 && i <= i32::MAX as i64 => {
                                if ints.iter().any(|(v, _)| *v == i) {
                                    all_int = false;
                                }
                                ints.push((i, ci));
                            }
                            _ => all_int = false,
                        }
                        match &e.kind {
                            ExprKind::String(s) => {
                                if strs.iter().any(|(v, _)| *v == s.value) {
                                    all_str = false;
                                }
                                strs.push((s.value.clone(), ci));
                            }
                            _ => all_str = false,
                        }
                        labels.push(x);
                    }
                }
            }
            let body = self.stmts(&c.body);
            clauses.push(SwitchClause {
                labels,
                test_cost,
                is_default,
                body,
            });
        }
        let constant_ok = n_labels > 0 && defaults <= 1;
        let primitive = matches!(
            st,
            Type::Int | Type::Str | Type::Real | Type::Bool | Type::Null
        );
        let shape = if constant_ok && all_int && (st == Type::Int || !primitive) {
            SwitchShape::Int {
                table: ints,
                guarded: st != Type::Int,
            }
        } else if constant_ok && all_str && (st == Type::Str || !primitive) {
            SwitchShape::Str {
                table: strs,
                guarded: st != Type::Str,
            }
        } else {
            SwitchShape::Chain
        };
        out.push(Stmt::Switch {
            subject,
            subject_cost,
            clauses,
            shape,
        });
    }

    // -----------------------------------------------------------------------------------------
    // Places

    /// Conversion of a local: its declared type, or in strict mode the type it takes from
    /// its initialiser (not a `for … in` variable's).
    fn var_conv(&self, v: usize) -> Conv {
        let var = &self.an.vars[v];
        match &var.declared {
            Some(t) => conv_of(t),
            None if self.strict && !self.foreach_vars.contains(&v) => inferred_conv(&var.ty),
            None => Conv::None,
        }
    }

    /// The value of each global before its declaration runs (oracle bcc97d9): a global of a
    /// primitive type (declared, or in strict mode inferred) holds its type's default (`0`,
    /// `0.0`, `false`, `""`, `0L`); the others null. (Typed arrays read as `[]` upstream: not
    /// modelled.)
    fn global_defaults(&self) -> Vec<Value> {
        let ds: Vec<Value> = self
            .an
            .globals
            .iter()
            .map(|g| {
                let t = match (&g.declared, self.strict) {
                    (Some(t), _) => t.clone(),
                    (None, true) => g.ty.clone(),
                    (None, false) => return Value::Null,
                };
                match t {
                    Type::Int | Type::Real | Type::Bool | Type::Str | Type::Big => {
                        default_of(&t, true)
                    }
                    _ => Value::Null,
                }
            })
            .collect();
        if ds.iter().all(Value::is_null) {
            Vec::new()
        } else {
            ds
        }
    }

    /// Conversion of a global (same rule as [`Self::var_conv`]).
    fn global_conv(&self, g: usize) -> Conv {
        let info = &self.an.globals[g];
        match &info.declared {
            Some(t) => conv_of(t),
            None if self.strict => inferred_conv(&info.ty),
            None => Conv::None,
        }
    }

    /// Key and element conversions of a container type.
    fn elem_convs(&self, t: &Type) -> (Conv, Conv) {
        match t {
            Type::Array(e) if !matches!(**e, Type::Any | Type::Empty) => {
                (Conv::None, strip_content(conv_of(e)))
            }
            Type::Map(k, v) => {
                let kc = if self.v5() && !matches!(**k, Type::Any | Type::Empty) {
                    conv_of(k)
                } else {
                    Conv::None
                };
                let vc = if matches!(**v, Type::Any | Type::Empty) {
                    Conv::None
                } else {
                    strip_content(conv_of(v))
                };
                (kc, vc)
            }
            _ => (Conv::None, Conv::None),
        }
    }

    /// `e` reads the hidden Java parameter `ai` or `values` (v2–4 anonymous functions of
    /// methods), which equal nothing (TestClass.java:762).
    fn is_java_ai(&self, e: &ast::Expr) -> bool {
        let e = match &e.kind {
            ExprKind::Paren(inner) => inner,
            _ => e,
        };
        matches!(
            self.an.java_shadow.get(&leekscript_analysis::NodeId::of(e)),
            Some(JavaShadow::Ai | JavaShadow::Values)
        )
    }

    /// `e` (in parentheses or not) reads an element of a container of a primitive element
    /// type: the container, the index and the non-nullable element conversion.
    fn primitive_cell<'e>(&self, e: &'e ast::Expr) -> Option<(&'e ast::Expr, &'e ast::Expr, Conv)> {
        match &e.kind {
            ExprKind::Paren(inner) => self.primitive_cell(inner),
            ExprKind::Index {
                target,
                index,
                optional: false,
            } => {
                let c = self.elem_convs(&self.an.type_of(&**target)).1;
                matches!(c, Conv::Int(_) | Conv::Real(_) | Conv::Bool(_))
                    .then_some((&**target, &**index, c))
            }
            _ => None,
        }
    }

    /// [`Self::primitive_cell`] of an array (not a map).
    fn primitive_array_cell(&self, e: &ast::Expr) -> bool {
        self.primitive_cell(e).is_some_and(|(target, _, _)| {
            matches!(self.an.type_of(target).without_null(), Type::Array(_))
        })
    }

    /// Lowers `e` as a value stored into a slot of type `target`: literal containers get
    /// their elements converted; the slot conversion keeps its v5 content check only when the
    /// static types do not already guarantee it.
    fn typed_value(&mut self, e: &ast::Expr, target: Option<&Type>) -> (Expr, i64) {
        let (x, c) = self.expr(e);
        let Some(target) = target else { return (x, c) };
        (self.convert_literal_at(x, e, target), c)
    }

    /// [`convert_literal`] of the lowered `x` of `e`: in v5 an array literal's elements
    /// stored as `real` (not `real?`) are converted only when statically `integer` (the
    /// reference converts a primitive integer only: `var x = 3; Array<real> a = [x]` keeps 3).
    fn convert_literal_at(&self, x: Expr, e: &ast::Expr, target: &Type) -> Expr {
        let mut node = e;
        while let ExprKind::Paren(inner) = &node.kind {
            node = inner;
        }
        match (x, target.without_null(), &node.kind) {
            (Expr::Array(items), Type::Array(el), ExprKind::Array(asts))
                if self.v5() && items.len() == asts.len() =>
            {
                let items = items
                    .into_iter()
                    .zip(asts)
                    .map(|(i, a)| match &*el {
                        Type::Real if self.an.type_of(a) == Type::Int => {
                            Expr::Cast(Box::new(i), Conv::Real(true))
                        }
                        t if t.without_null() == Type::Real => i,
                        // As `convert_literal`: a literal `null` element stays null.
                        _ if scalar_elem(&el) => {
                            let mut c = conv_of(&el);
                            set_nullable(&mut c);
                            Expr::Cast(Box::new(i), c)
                        }
                        _ => self.convert_literal_at(i, a, &el),
                    })
                    .collect();
                Expr::Array(items)
            }
            (x, _, _) => convert_literal(x, target, self.v5()),
        }
    }

    /// [`Self::store_conv`] for an expression: literal containers are never checked.
    fn store_conv_expr(&self, target: &Type, e: &ast::Expr) -> Conv {
        let mut x = e;
        while let ExprKind::Paren(inner) = &x.kind {
            x = inner;
        }
        if matches!(
            x.kind,
            ExprKind::Array(_) | ExprKind::Map(_) | ExprKind::Set(_)
        ) || self.sized_array(x)
        {
            return strip_content(conv_of(target));
        }
        let vt = self.an.type_of(e);
        // The reference checks the content of a value whose static type is exactly `any`
        // (`JavaWriter.contentCheckCode`); a ternary or `??` mixing `any` with another type is a
        // compound type there (`any | Array<integer>`, `any | null`): not checked (oracle).
        if vt.is_any() && !self.exactly_any(x) {
            return strip_content(conv_of(target));
        }
        self.store_conv(target, &vt)
    }

    /// v4 strict `a == b` of two calls of array elements (`t[0](x) == t[1](x)`) typed
    /// `integer`: the reference writes them as two boxed Java integers and compares their
    /// identity (LeekScript 61c1f5f, oracle; non-strict code and v5 compare the values, and so
    /// does `!=`).
    fn boxed_calls(&self, a: &ast::Expr, b: &ast::Expr) -> bool {
        fn element_call(e: &ast::Expr) -> bool {
            match &e.kind {
                ExprKind::Paren(inner) => element_call(inner),
                ExprKind::Call { callee, .. } => matches!(callee.kind, ExprKind::Index { .. }),
                _ => false,
            }
        }
        self.version == 4
            && self.strict
            && element_call(a)
            && element_call(b)
            && self.an.type_of(a) == Type::Int
            && self.an.type_of(b) == Type::Int
    }

    /// Whether `e` is a v5 `new Array(n[, value])`, whose value is converted for its target
    /// like a literal's elements (no content check).
    fn sized_array(&self, e: &ast::Expr) -> bool {
        let ExprKind::Unary {
            op: UnaryOp::New,
            operand,
            ..
        } = &e.kind
        else {
            return false;
        };
        let ExprKind::Call { callee, args } = &operand.kind else {
            return false;
        };
        self.v5()
            && matches!(args.len(), 1 | 2)
            && matches!(self.an.binding(&**callee), Some(Binding::BuiltinClass(b)) if b == "Array")
    }

    /// Whether the reference types `e` as exactly `any` (not a compound type containing it):
    /// `Type.compound` keeps `any | T` apart from `any` for a ternary's branches and for `??`.
    fn exactly_any(&self, e: &ast::Expr) -> bool {
        match &e.kind {
            ExprKind::Paren(x) => self.exactly_any(x),
            ExprKind::Ternary {
                then, otherwise, ..
            } => self.exactly_any(then) && self.exactly_any(otherwise),
            ExprKind::Binary {
                op: ast::BinaryOp::Coalesce,
                left,
                right,
                ..
            } => self.exactly_any(left) && self.exactly_any(right),
            _ => self.an.type_of(e).is_any(),
        }
    }

    /// The slot conversion for a value of static type `vt` stored into `target`.
    fn store_conv(&self, target: &Type, vt: &Type) -> Conv {
        let conv = conv_of(target);
        // No content check when the source is statically a container of `any` elements.
        let src_container = match vt.without_null() {
            Type::Array(e) | Type::Set(e) => e.is_any(),
            Type::Map(k, v) => k.is_any() && v.is_any(),
            _ => false,
        };
        let fits = |t: &Type| matches!(target.accepts(t, self.an), Cast::Equals | Cast::Upcast);
        if src_container
            || fits(vt)
            || (vt.can_be_null() && !vt.is_any() && fits(&vt.without_null()))
        {
            strip_content(conv)
        } else {
            conv
        }
    }

    /// Whether `e` is statically of type `target`: the reference then does not cast it, so
    /// that `null` passes a container type.
    fn fits(&self, target: &Type, e: &ast::Expr) -> bool {
        matches!(
            target.accepts(&self.an.type_of(e), self.an),
            Cast::Equals | Cast::Upcast
        )
    }

    /// The conversion of `e` stored into a variable declared `target`:
    /// [`Self::store_conv_expr`], letting `null` through when `e` is statically of type
    /// `target`.
    fn slot_conv(&self, target: &Type, e: &ast::Expr) -> Conv {
        let c = self.store_conv_expr(target, e);
        if self.fits(target, e) {
            nullable_container(c)
        } else {
            c
        }
    }

    /// Value `x` of `e` given to a slot declared `target` whose own conversion lets `null`
    /// through a container type (parameters, returns, fields): cast first when `e` is not
    /// statically of that type (an argument's failure logged for parameter `site`); else
    /// the v5 content check of a value not guaranteeing it.
    fn checked(&self, x: Expr, target: &Type, e: &ast::Expr, site: Option<u32>) -> Expr {
        let conv = self.store_conv_expr(target, e);
        let refuses_null = matches!(
            conv,
            Conv::Array(false, _) | Conv::Map(false, ..) | Conv::Set(false, _)
        );
        if refuses_null && !self.fits(target, e) {
            let conv = if self.v5() { conv } else { strip_content(conv) };
            match site {
                Some(s) => Expr::ArgCast(Box::new(x), conv, s),
                None => Expr::Cast(Box::new(x), conv),
            }
        } else if self.v5() && has_content(&conv) {
            Expr::Cast(Box::new(x), nullable_container(conv))
        } else {
            x
        }
    }

    /// Argument `x` (of `e`) for parameter `site` typed `target` of a call through a value:
    /// cast at the call site when `e` is not statically of that container type.
    fn arg_cast(&self, x: Expr, target: &Type, e: &ast::Expr, site: u32) -> Expr {
        let conv = strip_content(conv_of(target));
        if matches!(
            conv,
            Conv::Array(false, _) | Conv::Map(false, ..) | Conv::Set(false, _)
        ) && !self.fits(target, e)
        {
            Expr::ArgCast(Box::new(x), conv, site)
        } else {
            x
        }
    }

    /// The parameters of the user function a direct call resolves to.
    fn param_types(&self, f: FuncId) -> Vec<Option<Type>> {
        self.an.funcs[f]
            .params
            .iter()
            .map(|&p| self.an.vars[p].declared.clone())
            .collect()
    }

    /// Method `name` taking `n` arguments, looked up from class `c` up (`statics`: static
    /// methods; `name` `constructor`: the constructors of `c`).
    fn method_of(&self, c: usize, name: &str, n: usize, statics: bool) -> Option<FuncId> {
        let ctor = name == "constructor";
        for k in self.an.class_chain(c) {
            let class = &self.an.classes[k];
            let list = if ctor {
                &class.constructors
            } else if statics {
                &class.static_methods
            } else {
                &class.methods
            };
            if let Some(m) = list
                .iter()
                .find(|m| (ctor || m.name == name) && m.min <= n && n <= m.max)
            {
                return Some(m.func);
            }
            if ctor {
                break;
            }
        }
        None
    }

    /// Arguments of a call resolved statically to user function `f` (when known): each not
    /// statically of its container parameter's type is cast at the call site (after v1).
    fn typed_args(&mut self, f: Option<FuncId>, args: &[ast::Expr]) -> (Vec<Expr>, i64) {
        let Some(f) = f.filter(|_| !self.v1()) else {
            return self.args(args);
        };
        let types = self.param_types(f);
        let mut cost = 0;
        let mut out = Vec::with_capacity(args.len());
        for (i, a) in args.iter().enumerate() {
            let declared = types.get(i).cloned().flatten();
            let (x, c) = self.typed_value(a, declared.as_ref());
            cost += c;
            out.push(match &declared {
                // Oracle (TestClass.java:802): a literal null passes a method's or a
                // constructor's container parameter.
                Some(_)
                    if is_null_literal(a)
                        && matches!(
                            self.an.funcs[f].kind,
                            leekscript_analysis::FuncKind::Method(_)
                                | leekscript_analysis::FuncKind::StaticMethod(_)
                                | leekscript_analysis::FuncKind::Constructor(_)
                        ) =>
                {
                    x
                }
                Some(t) => self.checked(x, t, a, Some(i as u32)),
                None => x,
            });
        }
        (out, cost)
    }

    fn has_static_field(&self, c: usize, name: &str) -> bool {
        self.an.class_chain(c).iter().any(|k| {
            self.an.classes[*k]
                .static_fields
                .iter()
                .any(|f| f.name == name)
        })
    }

    /// `o.f` on a receiver statically typed with a user class declaring field `f`: a direct
    /// access (a null receiver is a fatal UNKNOWN_FIELD).
    fn direct_member(&self, object: &ast::Expr, name: &str) -> bool {
        if matches!(object.kind, ExprKind::This | ExprKind::Super) {
            return false;
        }
        match self.an.type_of(object) {
            Type::Instance(c) => self
                .an
                .class_chain(c)
                .iter()
                .any(|k| self.an.classes[*k].fields.iter().any(|f| f.name == name)),
            _ => false,
        }
    }

    /// The construction of user class `c`: a class extending `Array` or `Map` (directly or
    /// through its parents) builds a plain empty array or map (oracle: `class A extends Array
    /// {}`, `new A()` is `[]`, charged 1 like any construction), with its static cost.
    fn new_callee(&self, c: usize) -> (Callee, i64) {
        let root = self.an.class_chain(c).last().copied().unwrap_or(c);
        match self.an.classes[root].builtin_parent.as_deref() {
            Some("Array") => (Callee::NewBuiltin(BuiltinClass::Array), 1),
            Some("Map") => (Callee::NewBuiltin(BuiltinClass::Map), 1),
            _ => (Callee::New(c), 0),
        }
    }

    /// A `static final` literal field read from the current code, when visible there.
    fn visible_constant(&self, c: usize, name: &str) -> Option<Value> {
        for k in self.an.class_chain(c) {
            if let Some(f) = self.an.classes[k]
                .static_fields
                .iter()
                .find(|f| f.name == name)
            {
                let v = self.constants.get(&(k, name.to_string()))?;
                let visible = match f.access {
                    ast::Access::Public => true,
                    ast::Access::Private => self.class_ctx == Some(k),
                    ast::Access::Protected => self
                        .class_ctx
                        .is_some_and(|cur| self.an.class_chain(cur).contains(&k)),
                };
                return visible.then(|| v.clone());
            }
        }
        None
    }

    /// Declared type of the field an assignable expression designates, when known statically.
    fn field_type(&self, e: &ast::Expr) -> Option<Type> {
        let (class, name, statics) = match &e.kind {
            ExprKind::Ident(_) => match self.an.binding(e)? {
                Binding::Field(c, n) => (*c, n.as_str(), false),
                _ => return None,
            },
            ExprKind::Member { object, name, .. } => {
                let (c, statics) = match (&object.kind, self.an.binding(&**object)) {
                    (ExprKind::This, _) => (self.class_ctx?, false),
                    (ExprKind::Super, _) => (
                        self.class_ctx.and_then(|c| self.an.classes[c].parent)?,
                        false,
                    ),
                    (_, Some(Binding::Class(c))) => (*c, true),
                    _ => match self.an.type_of(&**object) {
                        Type::Instance(c) => (c, false),
                        _ => return None,
                    },
                };
                (c, name.name.as_str(), statics)
            }
            _ => return None,
        };
        self.an.class_chain(class).into_iter().find_map(|k| {
            let c = &self.an.classes[k];
            let fields = if statics { &c.static_fields } else { &c.fields };
            fields
                .iter()
                .find(|f| f.name == name)
                .map(|f| f.declared.clone())
        })?
    }

    /// Inferred type of an assignable variable expression.
    fn inferred_of(&self, e: &ast::Expr) -> Option<Type> {
        match self.an.binding(e)? {
            Binding::Local(v) => Some(self.an.vars[*v].ty.clone()),
            Binding::Global(g) => Some(self.an.globals[*g].ty.clone()),
            _ => None,
        }
    }

    /// Declared type of an assignable variable expression.
    fn declared_of(&self, e: &ast::Expr) -> Option<Type> {
        match self.an.binding(e)? {
            Binding::Local(v) => self.an.vars[*v].declared.clone(),
            Binding::Global(g) => self.an.globals[*g].declared.clone(),
            _ => None,
        }
    }

    /// Arguments of a direct call to a user function: literal containers converted, v5
    /// content checks at the call site when the static types do not guarantee them.
    fn user_args(&mut self, f: FuncId, args: &[ast::Expr]) -> (Vec<Expr>, i64) {
        let mut cost = 0;
        let mut out = Vec::with_capacity(args.len());
        for (i, a) in args.iter().enumerate() {
            let declared = self.an.funcs[f]
                .params
                .get(i)
                .and_then(|&p| self.an.vars[p].declared.clone());
            let (x, c) = self.typed_value(a, declared.as_ref());
            cost += c;
            let x = match &declared {
                Some(t) if !self.v1() => self.checked(x, t, a, Some(i as u32)),
                _ => x,
            };
            let x = self.v1_ref_arg(a, x);
            out.push(x);
        }
        (out, cost)
    }

    fn var_place(&self, v: usize, conv: Conv) -> Place {
        let var = &self.an.vars[v];
        if var.func == self.cur {
            if var.captured {
                Place::Boxed(var.slot, conv)
            } else {
                Place::Local(var.slot, conv)
            }
        } else {
            match self.an.funcs[self.cur]
                .captures
                .iter()
                .position(|c| *c == v)
            {
                Some(i) => Place::Capture(i, conv),
                None => Place::Invalid,
            }
        }
    }

    fn var_expr(&self, v: usize) -> Expr {
        let var = &self.an.vars[v];
        if var.func == self.cur {
            if var.captured {
                Expr::Boxed(var.slot)
            } else {
                Expr::Local(var.slot)
            }
        } else {
            match self.an.funcs[self.cur]
                .captures
                .iter()
                .position(|c| *c == v)
            {
                Some(i) => Expr::Capture(i),
                None => Expr::Const(Value::Null),
            }
        }
    }

    fn binding_place(&self, b: &ast::ForBinding) -> Place {
        if let Some(v) = self.an.decl(b) {
            // Oracle: a declared `for … in` variable takes the elements by a plain cast,
            // `null` included.
            return self.var_place(v, nullable_container(self.var_conv(v)));
        }
        match self.an.binding(b) {
            Some(Binding::Local(v)) => {
                let conv = self.var_conv(*v);
                self.var_place(*v, conv)
            }
            Some(Binding::Global(g)) => {
                let conv = self.global_conv(*g);
                Place::Global(*g, conv)
            }
            _ => Place::Invalid,
        }
    }

    /// Lowers an assignment target; returns the place and its static cost.
    fn place(&mut self, e: &ast::Expr) -> (Place, i64) {
        if let Some(JavaShadow::Local(v)) = self
            .an
            .java_shadow
            .get(&leekscript_analysis::NodeId::of(e))
            .copied()
        {
            // The field access's cost (oracle bcc97d9).
            let conv = self.var_conv(v);
            return (self.var_place(v, conv), 1);
        }
        match &e.kind {
            ExprKind::Paren(inner) => self.place(inner),
            ExprKind::Postfix {
                op: ast::PostfixOp::NonNull,
                operand,
                ..
            } => self.place(operand),
            ExprKind::Ident(_) => match self.an.binding(e) {
                Some(Binding::Local(v)) => {
                    let conv = self.var_conv(*v);
                    (self.var_place(*v, conv), 0)
                }
                Some(Binding::Global(g)) => {
                    let conv = self.global_conv(*g);
                    (Place::Global(*g, conv), 0)
                }
                Some(Binding::Field(_, n)) => (Place::ThisField(n.clone()), 1),
                Some(Binding::StaticField(c, n)) => (Place::Static(*c, n.clone()), 0),
                _ => (Place::Invalid, 0),
            },
            ExprKind::Index { target, index, .. } => {
                let tt = self.an.type_of(&**target);
                let (kc, vc) = self.elem_convs(&tt);
                let (t, tc) = self.expr(target);
                // Legacy spec §4.6: a typed v1 container variable holds null until assigned;
                // writing an element through it is a cast failure.
                let t = match self.declared_of(target) {
                    Some(Type::Array(_)) if self.v1() => Expr::TypedTarget(Box::new(t), "Array"),
                    Some(Type::Map(..)) if self.v1() => Expr::TypedTarget(Box::new(t), "Map"),
                    _ => t,
                };
                let (i, ic) = self.expr(index);
                (Place::Index(Box::new(t), Box::new(i), kc, vc), tc + ic)
            }
            ExprKind::Member { object, name, .. } => {
                if let ExprKind::Super = object.kind {
                    if let Some(Binding::Super(c)) = self.an.binding(&**object)
                        && let Some(p) = self.an.classes[*c].parent
                        && self.has_static_field(p, &name.name)
                    {
                        return (Place::Static(p, name.name.clone()), 1);
                    }
                    return (
                        Place::Member(Box::new(Expr::SuperThis), name.name.clone()),
                        1,
                    );
                }
                if self.direct_member(object, &name.name) {
                    let (o, oc) = self.expr(object);
                    return (
                        Place::Member(Box::new(Expr::Required(Box::new(o))), name.name.clone()),
                        oc + 1,
                    );
                }
                if let Some(Binding::Class(c)) = self.an.binding(&**object) {
                    return (Place::Static(*c, name.name.clone()), 0);
                }
                let class_receiver =
                    matches!(self.an.binding(&**object), Some(Binding::ThisClass(_)));
                let (o, oc) = self.expr(object);
                (
                    Place::Member(Box::new(o), name.name.clone()),
                    oc + if class_receiver { 0 } else { 1 },
                )
            }
            _ => (Place::Invalid, 0),
        }
    }

    // -----------------------------------------------------------------------------------------
    // Expressions

    /// Lowers an expression; returns it with its static cost.
    pub(crate) fn expr(&mut self, e: &ast::Expr) -> (Expr, i64) {
        if let Some(s) = self
            .an
            .java_shadow
            .get(&leekscript_analysis::NodeId::of(e))
            .copied()
        {
            // Oracle: `this.u_x` and `u_x` cost 1, `this['u_x']` nothing.
            let cost = i64::from(!matches!(e.kind, ExprKind::Index { .. }));
            return match s {
                JavaShadow::Local(v) => (self.var_expr(v), cost),
                JavaShadow::Thiz => (Expr::Const(Value::Null), 1),
                JavaShadow::Ai | JavaShadow::Values => (
                    Expr::Call(Callee::Static(0, "#java:values".into()), vec![]),
                    0,
                ),
            };
        }
        match &e.kind {
            ExprKind::Error => (Expr::Const(Value::Null), 0),
            ExprKind::Number(n) if matches!(n.value, ast::NumberValue::BigInteger(_)) => {
                match &n.value {
                    ast::NumberValue::BigInteger(s) => match s.parse::<num_bigint::BigInt>() {
                        Ok(b) => (Expr::BigLit(b), 0),
                        Err(_) => (Expr::Const(Value::Null), 0),
                    },
                    _ => (Expr::Const(Value::Null), 0),
                }
            }
            ExprKind::Number(_) | ExprKind::String(_) | ExprKind::Bool(_) | ExprKind::Null => {
                (Expr::Const(self.literal(e).unwrap_or(Value::Null)), 0)
            }
            ExprKind::Template(parts) => {
                let mut xs = Vec::new();
                let mut cost = 0;
                for p in parts {
                    match p {
                        ast::TemplatePart::Text(s, _) => {
                            xs.push(Expr::Const(Value::Str(self.intern(&s.value))));
                        }
                        ast::TemplatePart::Expr(x) => {
                            let (x, c) = self.expr(x);
                            cost += c;
                            xs.push(x);
                        }
                    }
                }
                let n = xs.len() as i64;
                (Expr::Template(xs), cost + (n - 1).max(0))
            }
            ExprKind::Ident(_) => self.ident(e),
            ExprKind::This => (Expr::This, 0),
            ExprKind::Class => match self.an.binding(e) {
                Some(Binding::ThisClass(c)) => (Expr::ThisClass(*c), 0),
                _ => (Expr::Const(Value::Null), 0),
            },
            ExprKind::Super => match self.an.binding(e) {
                Some(Binding::Super(c)) => match self.an.classes[*c].parent {
                    Some(p) => (Expr::ClassValue(p), 0),
                    None => (Expr::Const(Value::Null), 0),
                },
                _ => (Expr::Const(Value::Null), 0),
            },
            ExprKind::Array(items) => {
                let mut cost = 0;
                let xs = items
                    .iter()
                    .map(|x| {
                        let (x, c) = self.expr(x);
                        cost += 2 + c;
                        x
                    })
                    .collect();
                if self.legacy() {
                    return (Expr::LegacyArray(xs), cost);
                }
                (Expr::Array(xs), cost)
            }
            ExprKind::Map(entries) => {
                let mut cost = 0;
                let xs = entries
                    .iter()
                    .map(|en| {
                        let (k, kc) = self.expr(&en.key);
                        let (v, vc) = self.expr(&en.value);
                        cost += 2 + kc + vc;
                        (k, v)
                    })
                    .collect();
                if self.legacy() {
                    return (Expr::LegacyMap(xs), cost);
                }
                (Expr::Map(xs), cost)
            }
            ExprKind::Set(items) => {
                let mut cost = 0;
                let xs = items
                    .iter()
                    .map(|it| match it {
                        ast::SetItem::Value(x) => {
                            let (x, c) = self.expr(x);
                            cost += 2 + c;
                            SetElem::Value(x)
                        }
                        ast::SetItem::Range(a, b) => {
                            let (a, ac) = self.expr(a);
                            let (b, bc) = self.expr(b);
                            cost += 2 + ac + 2 + bc;
                            SetElem::Range(a, b)
                        }
                    })
                    .collect();
                (Expr::Set(xs), cost)
            }
            ExprKind::Interval(i) => {
                let lower = i.lower.as_ref().map(|x| self.expr(x));
                let upper = i.upper.as_ref().map(|x| self.expr(x));
                let cost =
                    2 + lower.as_ref().map_or(0, |x| x.1) + upper.as_ref().map_or(0, |x| x.1);
                let kind = match self.an.type_of(e) {
                    Type::Interval(t) => match *t {
                        Type::Int => IntervalKind::Int,
                        Type::Real | Type::Empty => IntervalKind::Real,
                        _ => IntervalKind::Dynamic,
                    },
                    _ => IntervalKind::Dynamic,
                };
                (
                    Expr::Interval {
                        lower: lower.map(|x| Box::new(x.0)),
                        upper: upper.map(|x| Box::new(x.0)),
                        left_closed: i.lower_closed,
                        right_closed: i.upper_closed,
                        kind,
                    },
                    cost,
                )
            }
            ExprKind::Object(fields) => {
                let mut cost = 0;
                let xs = fields
                    .iter()
                    .map(|f| {
                        let (x, c) = self.expr(&f.value);
                        cost += c;
                        (f.key.name.clone(), x)
                    })
                    .collect();
                (Expr::Object(xs), cost)
            }
            ExprKind::Paren(inner) => self.expr(inner),
            ExprKind::Unary { op, operand, .. } => self.unary(e, *op, operand),
            ExprKind::Postfix { op, operand, .. } => match op {
                ast::PostfixOp::NonNull => {
                    let (x, c) = self.expr(operand);
                    let t = self.an.type_of(&**operand);
                    let conv = match t.without_null() {
                        Type::Int => Conv::Int(false),
                        Type::Real => Conv::Real(false),
                        _ => Conv::None,
                    };
                    (Expr::NonNull(Box::new(x), conv), c + 1)
                }
                ast::PostfixOp::Inc | ast::PostfixOp::Dec => {
                    let (p, c) = self.place(operand);
                    (
                        Expr::IncDec {
                            place: Box::new(p),
                            inc: *op == ast::PostfixOp::Inc,
                            prefix: false,
                        },
                        c + 1,
                    )
                }
            },
            ExprKind::Binary {
                op, left, right, ..
            } => self.binary(*op, left, right),
            ExprKind::Ternary {
                cond,
                then,
                otherwise,
            } => {
                let (c, cc) = self.expr(cond);
                let cc = if self.v5() && is_not(cond) {
                    cc - 1
                } else {
                    cc
                };
                let (a, ac) = self.expr(then);
                let (b, bc) = self.expr(otherwise);
                if ac == bc {
                    (
                        Expr::Ternary(Box::new(c), Box::new(a), Box::new(b)),
                        1 + cc + ac,
                    )
                } else {
                    let wrap = |x: Expr, c: i64| {
                        if c != 0 {
                            Expr::Charge(Box::new(x), c)
                        } else {
                            x
                        }
                    };
                    (
                        Expr::Ternary(Box::new(c), Box::new(wrap(a, ac)), Box::new(wrap(b, bc))),
                        1 + cc,
                    )
                }
            }
            ExprKind::Cast { expr, ty } => {
                let (x, c) = self.expr(expr);
                let target = self.an.type_of(e);
                let _ = ty;
                let conv = self.slot_conv(&target, expr);
                (Expr::As(Box::new(x), conv), c + 1)
            }
            ExprKind::Call { callee, args } => self.call(e, callee, args),
            ExprKind::Index {
                target,
                index,
                optional,
            } => {
                // `this['f']` on a field declared by the current class is a direct access.
                if let (ExprKind::This, ExprKind::String(k), Some(c)) =
                    (&target.kind, &index.kind, self.class_ctx)
                    && self
                        .an
                        .class_chain(c)
                        .iter()
                        .any(|x| self.an.classes[*x].fields.iter().any(|f| f.name == k.value))
                {
                    return (Expr::ThisField(k.value.clone()), 0);
                }
                let tt = self.an.type_of(&**target);
                let check = read_check(&self.elem_convs(&tt).1, !self.legacy());
                let (t, tc) = self.expr(target);
                let (i, ic) = self.expr(index);
                (
                    Expr::Index(Box::new(t), Box::new(i), *optional, check),
                    tc + ic,
                )
            }
            ExprKind::Slice {
                target,
                start,
                end,
                step,
                optional,
                ..
            } => {
                let (t, mut cost) = self.expr(target);
                let mut part = |x: &Option<Box<ast::Expr>>, cost: &mut i64| {
                    x.as_ref().map(|x| {
                        let (x, c) = self.expr(x);
                        *cost += c;
                        Box::new(x)
                    })
                };
                let s = part(start, &mut cost);
                let en = part(end, &mut cost);
                let st = part(step, &mut cost);
                (Expr::Slice(Box::new(t), s, en, st, *optional), cost)
            }
            ExprKind::Member {
                object,
                name,
                optional,
            } => self.member(object, name, *optional),
            ExprKind::Function(f) => {
                let id = self.an.func_of(&**f).unwrap_or(0);
                self.lower_closure(id, &f.params, &f.body.statements);
                (Expr::Closure(id, self.cap_srcs(id)), 0)
            }
            ExprKind::Lambda(l) => {
                let id = self.an.func_of(&**l).unwrap_or(0);
                self.lower_lambda(id, l);
                (Expr::Closure(id, self.cap_srcs(id)), 0)
            }
            ExprKind::Match(m) => {
                let (s, mut cost) = self.expr(&m.subject);
                let mut arms = Vec::new();
                for arm in &m.arms {
                    let pats = arm.patterns.as_ref().map(|ps| {
                        ps.iter()
                            .map(|p| {
                                let (x, c) = self.expr(p);
                                cost += 1 + c;
                                x
                            })
                            .collect()
                    });
                    let (v, vc) = self.expr(&arm.value);
                    let v = if vc != 0 {
                        Expr::Charge(Box::new(v), vc)
                    } else {
                        v
                    };
                    arms.push((pats, v));
                }
                // `_` is taken when no other arm matches, wherever it is written (checked on
                // the Java generator, 2026-12-15): the default arm goes last.
                let (mut arms, defaults): (Vec<_>, Vec<_>) =
                    arms.into_iter().partition(|(p, _)| p.is_some());
                arms.extend(defaults.into_iter().take(1));
                (Expr::Match(Box::new(s), arms), cost)
            }
        }
    }

    fn cap_srcs(&self, f: FuncId) -> Vec<CapSrc> {
        self.an.funcs[f]
            .captures
            .iter()
            .map(|&v| {
                let var = &self.an.vars[v];
                if var.func == self.cur {
                    CapSrc::Slot(var.slot)
                } else {
                    let i = self.an.funcs[self.cur]
                        .captures
                        .iter()
                        .position(|c| *c == v)
                        .unwrap_or(0);
                    CapSrc::Capture(i)
                }
            })
            .collect()
    }

    fn lower_closure(&mut self, id: FuncId, params: &[ast::Param], body: &[ast::Stmt]) {
        self.lower_body(id, params, body, FuncKind::Lambda);
    }

    fn lower_lambda(&mut self, id: FuncId, l: &ast::LambdaExpr) {
        let saved = self.cur;
        self.cur = id;
        let mut ps = Vec::new();
        for p in &l.params {
            let Some(v) = self.an.decl(p) else { continue };
            let var = &self.an.vars[v];
            ps.push(Param {
                slot: var.slot,
                boxed: var.captured,
                conv: var.declared.as_ref().map_or(Conv::None, conv_of),
                default: None,
                copy: false,
                by_ref: false,
            });
        }
        let saved_fit = std::mem::replace(&mut self.returns_fit, true);
        let body = match &l.body {
            ast::LambdaBody::Expr(x) => {
                let (x, c) = self.expr(x);
                self.returns_fit = false;
                vec![Stmt::Return(Some(x), c)]
            }
            ast::LambdaBody::Block(b) => self.stmts(&b.statements),
        };
        let fit = std::mem::replace(&mut self.returns_fit, saved_fit);
        let info = &self.an.funcs[id];
        let (ret, ret_default) = if info.ret_declared {
            // Returns all statically of the return type: none converted (see lower_body).
            let ret = if fit { Conv::None } else { conv_of(&info.ret) };
            (ret, default_of(&info.ret, self.v5()))
        } else {
            (Conv::None, Value::Null)
        };
        self.funcs[id] = Some(Func {
            name: String::new(),
            kind: FuncKind::Lambda,
            params: ps,
            slots: info.slots,
            body,
            ret,
            ret_default,
        });
        self.cur = saved;
    }

    fn ident(&mut self, e: &ast::Expr) -> (Expr, i64) {
        let ExprKind::Ident(name) = &e.kind else {
            return (Expr::Const(Value::Null), 0);
        };
        match self.an.binding(e) {
            Some(Binding::Local(v)) => (self.var_expr(*v), 0),
            Some(Binding::Global(g)) => (Expr::Global(*g), 0),
            Some(Binding::Function(f)) => (Expr::FuncValue(*f), 0),
            Some(Binding::Class(c)) => (Expr::ClassValue(*c), 0),
            Some(Binding::BuiltinClass(b)) => match builtin_class(b) {
                Some(b) => (Expr::BuiltinClass(b), 0),
                None => (Expr::Const(Value::Null), 0),
            },
            Some(Binding::System(n)) => {
                if let Some(h) = self.host_value(n) {
                    (h, 0)
                } else if let Some(def) = stdlib::FUNCTIONS.iter().find(|d| d.name == n) {
                    (Expr::SystemValue(def.name), 0)
                } else {
                    (Expr::Const(Value::Null), 0)
                }
            }
            Some(Binding::Constant(n)) => (Expr::Const(self.constant(n)), 0),
            Some(Binding::Field(_, n)) => (Expr::ThisField(n.clone()), 1),
            Some(Binding::StaticField(c, n)) => match self.visible_constant(*c, n) {
                Some(v) => (Expr::Const(v), 0),
                None => (Expr::Static(*c, n.clone()), 0),
            },
            Some(Binding::Method(c, n)) => (Expr::MethodValue(*c, n.clone(), false), 0),
            Some(Binding::StaticMethod(c, n)) => (Expr::MethodValue(*c, n.clone(), true), 0),
            Some(Binding::This) => (Expr::This, 0),
            Some(Binding::ThisClass(c)) => (Expr::ThisClass(*c), 0),
            Some(Binding::Super(c)) => match self.an.classes[*c].parent {
                Some(p) => (Expr::ClassValue(p), 0),
                None => (Expr::Const(Value::Null), 0),
            },
            _ => {
                let _ = name;
                (Expr::Const(Value::Null), 0)
            }
        }
    }

    fn member(&mut self, object: &ast::Expr, name: &ast::Ident, optional: bool) -> (Expr, i64) {
        if let ExprKind::Super = object.kind {
            if let Some(Binding::Super(c)) = self.an.binding(object)
                && let Some(p) = self.an.classes[*c].parent
                && self.has_static_field(p, &name.name)
            {
                return (Expr::Static(p, name.name.clone()), 1);
            }
            return (
                Expr::Member(Box::new(Expr::SuperThis), name.name.clone(), optional),
                1,
            );
        }
        if !optional && self.direct_member(object, &name.name) {
            let (o, oc) = self.expr(object);
            return (
                Expr::Member(
                    Box::new(Expr::Required(Box::new(o))),
                    name.name.clone(),
                    false,
                ),
                oc + 1,
            );
        }
        // `C.f` on a class name costs nothing, but `C.class` is an ordinary access.
        let class_receiver = name.name != "class"
            && matches!(
                self.an.binding(object),
                Some(Binding::Class(_) | Binding::BuiltinClass(_) | Binding::ThisClass(_))
            );
        let reflection = matches!(
            name.name.as_str(),
            "name" | "super" | "fields" | "staticFields" | "methods" | "staticMethods" | "class"
        );
        if let Some(Binding::Class(c)) = self.an.binding(object)
            && !reflection
        {
            if let Some(v) = self.visible_constant(*c, &name.name) {
                return (Expr::Const(v), 0);
            }
            let has_static = self.an.class_chain(*c).iter().any(|k| {
                self.an.classes[*k]
                    .static_fields
                    .iter()
                    .any(|f| f.name == name.name)
            });
            if has_static {
                return (Expr::Static(*c, name.name.clone()), 0);
            }
        }
        let (o, oc) = self.expr(object);
        let extra = if class_receiver { 0 } else { 1 };
        (
            Expr::Member(Box::new(o), name.name.clone(), optional),
            oc + extra,
        )
    }

    fn unary(&mut self, e: &ast::Expr, op: UnaryOp, operand: &ast::Expr) -> (Expr, i64) {
        match op {
            UnaryOp::Neg => {
                let (x, c) = self.expr(operand);
                (Expr::Unary(UnOp::Neg, Box::new(x)), c + 1)
            }
            UnaryOp::Not | UnaryOp::NotKeyword => {
                let (x, c) = self.expr(operand);
                (Expr::Unary(UnOp::Not, Box::new(x)), c + 1)
            }
            UnaryOp::BitNot => {
                let (x, c) = self.expr(operand);
                // Same rule as the binary bitwise operators (oracle bcc97d9): v1–4 read a
                // big value held by a non-big static type as its low 64 bits.
                let t = self.an.type_of(operand);
                let x = if statically_big(&t) || self.v5() {
                    x
                } else {
                    low64(x, &t)
                };
                (Expr::Unary(UnOp::BitNot, Box::new(x)), c + 1)
            }
            UnaryOp::Ref => self.expr(operand),
            UnaryOp::PreInc | UnaryOp::PreDec => {
                let (p, c) = self.place(operand);
                (
                    Expr::IncDec {
                        place: Box::new(p),
                        inc: op == UnaryOp::PreInc,
                        prefix: true,
                    },
                    c + 1,
                )
            }
            UnaryOp::New => {
                let _ = e;
                match &operand.kind {
                    ExprKind::Ident(_) => match self.an.binding(operand) {
                        Some(Binding::Class(c)) => {
                            let (callee, cost) = self.new_callee(*c);
                            (Expr::Call(callee, Vec::new()), cost)
                        }
                        Some(Binding::BuiltinClass(b)) => match builtin_class(b) {
                            Some(b) => (Expr::Call(Callee::NewBuiltin(b), Vec::new()), 0),
                            None => (Expr::Const(Value::Null), 0),
                        },
                        _ => {
                            let (x, c) = self.expr(operand);
                            (Expr::Call(Callee::Value(Box::new(x)), Vec::new()), c)
                        }
                    },
                    _ => self.expr(operand),
                }
            }
        }
    }

    fn binary(&mut self, op: BinaryOp, left: &ast::Expr, right: &ast::Expr) -> (Expr, i64) {
        use BinaryOp::*;
        if op.is_assignment() {
            return self.assignment(op, left, right);
        }
        match op {
            And | Or => {
                let (a, ac) = self.expr(left);
                let (b, bc) = self.expr(right);
                let a = Expr::Charge(Box::new(a), ac + 1);
                let b = if bc != 0 {
                    Expr::Charge(Box::new(b), bc)
                } else {
                    b
                };
                let x = if op == And {
                    Expr::And(Box::new(a), Box::new(b))
                } else {
                    Expr::Or(Box::new(a), Box::new(b))
                };
                (x, 0)
            }
            Elvis => {
                let (a, ac) = self.expr(left);
                let (b, bc) = self.expr(right);
                let b = if bc != 0 {
                    Expr::Charge(Box::new(b), bc)
                } else {
                    b
                };
                (Expr::Elvis(Box::new(a), Box::new(b)), ac + 1)
            }
            Coalesce => {
                let (a, ac) = self.expr(left);
                let (b, bc) = self.expr(right);
                (Expr::Coalesce(Box::new(a), Box::new(b)), ac + bc + 1)
            }
            UnmappedShl3 => {
                let (a, ac) = self.expr(left);
                (Expr::Left(Box::new(a)), ac)
            }
            Instanceof
                if self.v5()
                    && matches!(
                        self.an.binding(right),
                        Some(Binding::Class(c)) if self.an.classes[*c].enum_info.is_some()
                    ) =>
            {
                let Some(Binding::Class(c)) = self.an.binding(right).cloned() else {
                    unreachable!()
                };
                let (a, ac) = self.expr(left);
                // Oracle: `x instanceof Color` costs 4 (a table lookup), whatever the size.
                (Expr::Call(Callee::Static(c, "#is".into()), vec![a]), ac + 3)
            }
            Eq | Ne | StrictEq | StrictNe | Is | IsNot
                if self.is_java_ai(left) || self.is_java_ai(right) =>
            {
                // Oracle (bcc97d9): v2–4 `ai` (the AI object) equals nothing.
                let other = if self.is_java_ai(left) { right } else { left };
                let (x, c) = self.expr(other);
                let r = || Expr::Const(Value::Bool(matches!(op, Ne | StrictNe | IsNot)));
                // The read of `ai` and the comparison: 1 each.
                (
                    Expr::Ternary(Box::new(x), Box::new(r()), Box::new(r())),
                    c + 2,
                )
            }
            Eq | Ne | StrictEq | StrictNe | Is | IsNot
                if self.strict
                    && !self.v5()
                    && (is_null_literal(left) && self.primitive_array_cell(right)
                        || is_null_literal(right) && self.primitive_array_cell(left)) =>
            {
                // Oracle (bcc97d9): v1–4 strict compare a primitive array element with null as
                // the element's type: a missing element fails the cast. A map's missing value
                // stays null (`Map<integer, integer> m = [:]; m[5] != null` is false).
                let cell = |vm: &mut Self, e: &ast::Expr| -> (Expr, i64) {
                    match vm.primitive_cell(e) {
                        Some((target, index, conv)) => {
                            let (t, tc) = vm.expr(target);
                            let (i, ic) = vm.expr(index);
                            let read = Expr::Index(Box::new(t), Box::new(i), false, conv.clone());
                            (Expr::NonNull(Box::new(read), conv), tc + ic)
                        }
                        None => vm.expr(e),
                    }
                };
                let (a, ac) = cell(self, left);
                let (b, bc) = cell(self, right);
                let bop = match op {
                    Eq if self.legacy() => BinOp::LooseEq,
                    Ne if self.legacy() => BinOp::LooseNe,
                    Eq | StrictEq | Is => BinOp::Eq,
                    _ => BinOp::Ne,
                };
                (Expr::Binary(bop, Box::new(a), Box::new(b)), ac + bc + 1)
            }
            StrictEq if matches!(right.kind, ExprKind::Null) => {
                let lt = self.an.type_of(left);
                // Oracle (bcc97d9): v5 strict reads a missing primitive element as null.
                if matches!(lt, Type::Bool | Type::Int | Type::Real)
                    && !(self.strict && self.primitive_cell(left).is_some())
                {
                    return (Expr::IsNullFalse, 1);
                }
                let (a, ac) = self.expr(left);
                let (b, bc) = self.expr(right);
                (
                    Expr::Binary(BinOp::Eq, Box::new(a), Box::new(b)),
                    ac + bc + 1,
                )
            }
            _ => {
                let bop = match op {
                    Add => BinOp::Add,
                    Sub => BinOp::Sub,
                    Mul => BinOp::Mul,
                    Div if self.v1() => BinOp::DivV1,
                    Div => BinOp::Div,
                    IntDiv => BinOp::IntDiv,
                    Mod if self.v1()
                        && !(self.an.type_of(left) == Type::Int
                            && self.an.type_of(right) == Type::Int) =>
                    {
                        BinOp::ModV1
                    }
                    Mod => BinOp::Mod,
                    Pow => BinOp::Pow,
                    BitAnd => BinOp::BitAnd,
                    BitOr => BinOp::BitOr,
                    BitXor => BinOp::BitXor,
                    Shl => BinOp::Shl,
                    Shr => BinOp::Shr,
                    UShr => BinOp::UShr,
                    Lt => BinOp::Lt,
                    Le => BinOp::Le,
                    Gt => BinOp::Gt,
                    Ge => BinOp::Ge,
                    Eq if self.legacy() => BinOp::LooseEq,
                    Ne if self.legacy() => BinOp::LooseNe,
                    Eq if self.boxed_calls(left, right) => BinOp::BoxedEq,
                    Eq | StrictEq | Is => BinOp::Eq,
                    Ne | StrictNe | IsNot => BinOp::Ne,

                    Xor => BinOp::Xor,
                    In => BinOp::In,
                    NotIn => BinOp::NotIn,
                    Instanceof => BinOp::Instanceof,
                    _ => BinOp::Add,
                };
                // `null - null` compiles to 0, `null ** null` to 1 (semantics §4.2, §4.6).
                let (a, ac) = self.expr(left);
                let (b, bc) = self.expr(right);
                // A statically big operand that may be null is converted (big operator).
                let big_operand = |vm: &Self, x: Expr, e: &ast::Expr| -> Expr {
                    let t = vm.an.type_of(e);
                    if matches!(
                        bop,
                        BinOp::IntDiv
                            | BinOp::BitAnd
                            | BinOp::BitOr
                            | BinOp::BitXor
                            | BinOp::Shl
                            | BinOp::Shr
                            | BinOp::UShr
                    ) && t.can_be_null()
                        && t.without_null() == Type::Big
                    {
                        Expr::Cast(Box::new(x), Conv::Big(false))
                    } else {
                        x
                    }
                };
                let a = big_operand(self, a, left);
                let b = big_operand(self, b, right);
                // Bitwise operators and `\` use the big-integer operator only when an operand is
                // statically a big integer (or an integer/big-integer union); otherwise the
                // integer operator applies, a big value read as its low 64 bits.
                let (a, b) = if matches!(
                    bop,
                    BinOp::IntDiv
                        | BinOp::BitAnd
                        | BinOp::BitOr
                        | BinOp::BitXor
                        | BinOp::Shl
                        | BinOp::Shr
                        | BinOp::UShr
                ) {
                    let (tl, tr) = (self.an.type_of(left), self.an.type_of(right));
                    // Oracle (upstream 7d80a61): v5 also when an operand may hold one (any,
                    // a union with big_integer): the operator follows the run-time values.
                    if statically_big(&tl)
                        || statically_big(&tr)
                        || (self.v5() && (may_be_big(&tl) || may_be_big(&tr)))
                    {
                        (a, b)
                    } else {
                        (low64(a, &tl), low64(b, &tr))
                    }
                } else {
                    (a, b)
                };
                let both_null =
                    matches!(left.kind, ExprKind::Null) && matches!(right.kind, ExprKind::Null);
                if both_null && op == Sub {
                    return (Expr::Const(Value::Int(0)), op_cost(op));
                }
                if both_null && op == Pow {
                    return (Expr::Const(Value::Int(1)), op_cost(op));
                }
                (
                    Expr::Binary(bop, Box::new(a), Box::new(b)),
                    ac + bc + op_cost(op),
                )
            }
        }
    }

    fn assignment(&mut self, op: BinaryOp, left: &ast::Expr, right: &ast::Expr) -> (Expr, i64) {
        use BinaryOp::*;
        let (mut p, pc) = self.place(left);
        let declared = if op == Assign {
            self.declared_of(left)
        } else {
            None
        };
        let (v, vc) = self.typed_value(right, declared.as_ref());
        // A field stores `null` unchecked: a value not statically of its container type is
        // cast first (not for a static field named alone, oracle).
        let v = match self.field_type(left).filter(|_| op == Assign) {
            Some(t) => self.checked(v, &t, right, None),
            None => v,
        };
        // v2–3: a strict-mode variable typed by its initialiser takes a value statically of
        // its type as it is, `null` included (oracle; v4+ checks it).
        if declared.is_none()
            && op == Assign
            && self.strict
            && !self.v1()
            && self.version <= 3
            && let Some(t) = self.inferred_of(left)
            && self.fits(&t, right)
            && let Place::Local(_, conv)
            | Place::Boxed(_, conv)
            | Place::Capture(_, conv)
            | Place::Global(_, conv) = &mut p
        {
            *conv = nullable_container(std::mem::replace(conv, Conv::None));
        }
        if let Some(d) = &declared {
            let c = self.slot_conv(d, right);
            match &mut p {
                Place::Local(_, conv)
                | Place::Boxed(_, conv)
                | Place::Capture(_, conv)
                | Place::Global(_, conv) => *conv = c,
                _ => {}
            }
        }
        // Legacy spec §4.2: v1 element writes always copy; global writes copy a cell.
        let v = match (&p, op) {
            (Place::Index(..), Assign) if self.v1() => Expr::Copy(Box::new(v)),
            (Place::Global(..), Assign) => self.v1_store(right, v),
            _ => v,
        };
        let mut cost = pc + vc + op_cost(op);
        let var_target = matches!(
            p,
            Place::Local(..) | Place::Boxed(..) | Place::Capture(..) | Place::Global(..)
        );
        // Legacy spec §4.2: v1 `x = @y` on a captured `x` aliases `y`'s cell.
        if op == Assign
            && self.v1()
            && matches!(p, Place::Boxed(..) | Place::Capture(..))
            && let ExprKind::Unary {
                op: UnaryOp::Ref,
                operand,
                ..
            } = &right.kind
            && let Some(Binding::Local(src)) = self.an.binding(&**operand)
            && self.an.vars[*src].func == self.cur
        {
            let slot = self.an.vars[*src].slot;
            return (Expr::Alias(Box::new(p), slot), cost);
        }
        let x = match op {
            Assign => Expr::Assign(Box::new(p), Box::new(v)),
            CoalesceAssign => Expr::CoalesceAssign(Box::new(p), Box::new(v)),
            UnmappedShl3Assign => Expr::Assign(Box::new(p), Box::new(Expr::Const(Value::Null))),
            _ => {
                let aop = match op {
                    AddAssign => AssignOp::Add,
                    SubAssign => AssignOp::Sub,
                    MulAssign => AssignOp::Mul,
                    DivAssign => AssignOp::Div,
                    IntDivAssign => AssignOp::IntDiv,
                    ModAssign => AssignOp::Mod,
                    PowAssign => AssignOp::Pow,
                    ShlAssign => AssignOp::Shl,
                    ShrAssign => AssignOp::Shr,
                    UShrAssign => AssignOp::UShr,
                    BitAndAssign => AssignOp::BitAnd,
                    BitOrAssign => AssignOp::BitOr,
                    // Legacy spec §5.4: `^=` is power-assign in v1 (+7).
                    _ if self.v1() => {
                        cost += op_cost(PowAssign) - op_cost(op);
                        AssignOp::Pow
                    }
                    _ => AssignOp::BitXor,
                };
                let aop = match aop {
                    AssignOp::Div if self.v1() && var_target => AssignOp::DivV1,
                    AssignOp::Mod if self.v1() && var_target => AssignOp::ModV1,
                    other => other,
                };
                Expr::Compound(aop, Box::new(p), Box::new(v))
            }
        };
        (x, cost)
    }

    fn args(&mut self, args: &[ast::Expr]) -> (Vec<Expr>, i64) {
        let mut cost = 0;
        let xs = args
            .iter()
            .map(|a| {
                let (x, c) = self.expr(a);
                cost += c;
                x
            })
            .collect();
        (xs, cost)
    }

    /// Arguments of a call through a value (v1: variables and elements passed with their
    /// cells).
    fn value_args(&mut self, args: &[ast::Expr]) -> (Vec<Expr>, i64) {
        let mut cost = 0;
        let mut xs = Vec::with_capacity(args.len());
        for a in args {
            let (x, c) = self.expr(a);
            cost += c;
            let x = self.v1_ref_arg(a, x);
            xs.push(x);
        }
        (xs, cost)
    }

    fn system_def(&self, name: &str) -> Option<&'static FnDef> {
        match stdlib::lookup(name, self.version as u8) {
            Lookup::Found(def) => Some(def),
            _ => None,
        }
    }

    /// The text of a literal file argument resolved at compile time.
    fn literal_file(&self, arg: &ast::Expr) -> Option<Rc<str>> {
        self.an.file_args.get(&NodeId::of(arg)).cloned()
    }

    /// A host function's file argument: the file's text for a literal path, otherwise the
    /// path read at run time (Java `LeekRuntimeFileContent`).
    fn file_content(&self, arg: &ast::Expr, path: Expr) -> Expr {
        match self.literal_file(arg) {
            Some(text) => Expr::Const(Value::from(&*text)),
            None => Expr::Call(
                Callee::System(stdlib::runtime_file_content_def()),
                vec![path],
            ),
        }
    }

    fn call(&mut self, e: &ast::Expr, callee: &ast::Expr, args: &[ast::Expr]) -> (Expr, i64) {
        let _ = e;
        // Oracle (bcc97d9): v2–4 `typeOf(ai)` in an anonymous function of a method is 0.
        if let (ExprKind::Ident(n), [a]) = (&callee.kind, args)
            && n == "typeOf"
            && self.is_java_ai(a)
        {
            return (Expr::Const(Value::Int(0)), 2);
        }
        match &callee.kind {
            ExprKind::Super => {
                let f = self
                    .class_ctx
                    .and_then(|c| self.an.classes[c].parent)
                    .and_then(|p| self.method_of(p, "constructor", args.len(), false));
                let (xs, ac) = self.typed_args(f, args);
                let class = self.class_ctx.unwrap_or(0);
                return (Expr::Call(Callee::SuperCtor(class), xs), ac + 1);
            }
            ExprKind::Ident(name) => match self.an.binding(callee).cloned() {
                Some(Binding::Function(_))
                    if self
                        .an
                        .overload_dispatch
                        .contains_key(&leekscript_analysis::NodeId::of(callee)) =>
                {
                    let table =
                        &self.an.overload_dispatch[&leekscript_analysis::NodeId::of(callee)];
                    let cases = table
                        .iter()
                        .map(|(types, func)| OverloadCase {
                            kinds: types
                                .iter()
                                .map(|t| match t {
                                    Some(Type::Int) => Some(NumKind::Int),
                                    Some(Type::Real) => Some(NumKind::Real),
                                    Some(Type::Big) => Some(NumKind::Big),
                                    _ => None,
                                })
                                .collect(),
                            func: *func,
                        })
                        .collect();
                    let (xs, ac) = self.args(args);
                    return (Expr::Call(Callee::Overloads(cases), xs), ac);
                }
                Some(Binding::Function(f)) => {
                    if let Some(v) = self.eliminate(f, args) {
                        return (Expr::Const(v), 0);
                    }
                    let (xs, ac) = self.user_args(f, args);
                    return (Expr::Call(Callee::User(f), xs), ac);
                }
                Some(Binding::System(n)) => {
                    let (xs, ac) = self.args(args);
                    if let Some(h) = self.host_function(&n) {
                        // v1–2 calls with extra arguments ignore them (legacy spec §1.6).
                        let mut xs = xs;
                        if h.file_argument
                            && let (Some(a), Some(x)) = (args.first(), xs.first_mut())
                        {
                            // The host receives the file's text (or null), never a path.
                            let path = std::mem::replace(x, Expr::Const(Value::Null));
                            *x = self.file_content(a, path);
                        }
                        xs.truncate(h.max());
                        return (Expr::Call(Callee::Host(h.id), xs), ac + h.cost);
                    }
                    let Some(def) = self.system_def(&n) else {
                        return (Expr::Const(Value::Null), ac);
                    };
                    if n == "fileRead"
                        && let Some(text) = args.first().and_then(|a| self.literal_file(a))
                    {
                        // A literal path is replaced by the file's text at compile time.
                        return (Expr::Const(Value::from(&*text)), ac + def.cost);
                    }
                    if n == "getSourceLine" || n == "getSourceFile" {
                        // Replaced by a literal at compile time (operations §2.4).
                        let loc = self.sources.locate(callee.span.start as usize);
                        let v = if n == "getSourceLine" {
                            Value::Int(i64::from(loc.pos.line))
                        } else {
                            Value::from(self.sources.files()[loc.file].name.as_str())
                        };
                        return (Expr::Const(v), ac + def.cost);
                    }
                    // v1–2 system calls with extra arguments ignore them (legacy spec §1.6).
                    let mut xs = xs;
                    xs.truncate(def.max_args);
                    return (Expr::Call(Callee::System(def), xs), ac + def.cost);
                }
                Some(Binding::Class(c)) => {
                    let f = self.method_of(c, "constructor", args.len(), false);
                    let (xs, ac) = self.typed_args(f, args);
                    let (callee, cost) = self.new_callee(c);
                    return (Expr::Call(callee, xs), ac + cost);
                }
                Some(Binding::BuiltinClass(b)) => {
                    let (xs, ac) = self.args(args);
                    if let Some(b) = builtin_class(&b) {
                        return (Expr::Call(Callee::NewBuiltin(b), xs), ac);
                    }
                    return (Expr::Const(Value::Null), ac);
                }
                Some(Binding::Method(c, n)) | Some(Binding::StaticMethod(c, n)) => {
                    let statics =
                        matches!(self.an.binding(callee), Some(Binding::StaticMethod(..)));
                    let f = self.method_of(c, &n, args.len(), statics);
                    let (xs, ac) = self.typed_args(f, args);
                    let _ = name;
                    return (Expr::Call(Callee::ThisMethod(c, n), xs), ac);
                }
                _ => {}
            },
            ExprKind::Member {
                object,
                name,
                optional,
            } => {
                match self.an.binding(&**object).cloned() {
                    Some(Binding::Class(c))
                        if self.an.classes[c].enum_info.is_some()
                            && matches!(
                                name.name.as_str(),
                                "values" | "fromValue" | "fromName" | "nameOf"
                            )
                            && !self.an.classes[c]
                                .static_methods
                                .iter()
                                .any(|m| m.name == name.name) =>
                    {
                        let (xs, ac) = self.args(args);
                        // Oracle (bcc97d9): the call costs 2 plus the API's own cost.
                        return (
                            Expr::Call(Callee::Static(c, format!("#{}", name.name)), xs),
                            ac + 2,
                        );
                    }
                    Some(Binding::Class(c)) => {
                        if let Some(m) = self.an.classes[c].static_methods.iter().find(|m| {
                            m.name == name.name && m.min <= args.len() && args.len() <= m.max
                        }) && let Some(v) = self.eliminate(m.func, args)
                        {
                            let _ = v;
                        }
                        let f = self.method_of(c, &name.name, args.len(), true);
                        let (xs, ac) = self.typed_args(f, args);
                        return (Expr::Call(Callee::Static(c, name.name.clone()), xs), ac + 1);
                    }
                    Some(Binding::BuiltinClass(b)) if self.v5() => {
                        if let Some(def) = stdlib::lookup_static(&b, &name.name, self.version as u8)
                        {
                            let (xs, ac) = self.args(args);
                            return (Expr::Call(Callee::Namespace(def), xs), ac + def.cost);
                        }
                    }
                    Some(Binding::Super(c)) => {
                        let f = self.an.classes[c]
                            .parent
                            .and_then(|p| self.method_of(p, &name.name, args.len(), false));
                        let (xs, ac) = self.typed_args(f, args);
                        return (
                            Expr::Call(Callee::SuperMethod(c, name.name.clone()), xs),
                            ac + 1,
                        );
                    }
                    _ => {}
                }
                if let Some(Binding::ThisClass(c)) = self.an.binding(&**object).cloned() {
                    let f = self.method_of(c, &name.name, args.len(), true);
                    let (xs, ac) = self.typed_args(f, args);
                    return (
                        Expr::Call(Callee::ThisClassStatic(c, name.name.clone()), xs),
                        ac + 1,
                    );
                }
                if matches!(object.kind, ExprKind::Super) {
                    let f = self
                        .class_ctx
                        .and_then(|c| self.an.classes[c].parent)
                        .and_then(|p| self.method_of(p, &name.name, args.len(), false));
                    let (xs, ac) = self.typed_args(f, args);
                    let c = self.class_ctx.unwrap_or(0);
                    return (
                        Expr::Call(Callee::SuperMethod(c, name.name.clone()), xs),
                        ac + 1,
                    );
                }
                if let Some(&c) = self
                    .an
                    .enum_exprs
                    .get(&leekscript_analysis::NodeId::of(&**object))
                {
                    let (o, oc) = self.expr(object);
                    if name.name == "value" && args.is_empty() {
                        // The value itself (a constant is a literal); oracle bcc97d9: 1 op.
                        return (o, oc + 1);
                    }
                    let f = self.method_of(c, &name.name, args.len(), false);
                    let (xs, ac) = self.typed_args(f, args);
                    let (op, call) = match name.name.as_str() {
                        // Oracle (bcc97d9): a built-in call costs 2 plus its own cost.
                        "name" | "ordinal" if f.is_none() => (format!("#{}", name.name), 2),
                        m => (format!("#m:{m}"), 1),
                    };
                    let mut all = vec![o];
                    all.extend(xs);
                    return (Expr::Call(Callee::Static(c, op), all), oc + ac + call);
                }
                let receiver = match self.an.type_of(&**object) {
                    Type::Instance(c) => Some(c),
                    _ => None,
                };
                let dynamic = receiver.is_none();
                let (o, oc) = self.expr(object);
                let f = receiver.and_then(|c| self.method_of(c, &name.name, args.len(), false));
                let (mut xs, ac) = self.typed_args(f, args);
                let mut cost = oc + ac + 1;
                let mut resolved = false;
                // v5 method on a statically typed built-in value: declared − 1 (operations §2.4).
                if self.v5() {
                    let ot = self.an.type_of(&**object);
                    if let Some(recv) = receiver_of_type(&ot)
                        && let Some(def) =
                            stdlib::lookup_method(recv, &name.name, self.version as u8)
                    {
                        cost += def.cost - 1;
                        resolved = true;
                        // Typed containers check the stored elements (v5).
                        let (kc, vc) = match &ot {
                            Type::Set(e) if !matches!(**e, Type::Any | Type::Empty) => {
                                (Conv::None, conv_of(e))
                            }
                            t => self.elem_convs(t),
                        };
                        let slots: &[(usize, bool)] = match (&ot, name.name.as_str()) {
                            (Type::Array(_), "push" | "unshift" | "fill" | "insert") => {
                                &[(0, false)]
                            }
                            (Type::Set(_), "put") => &[(0, false)],
                            (Type::Map(..), "put") => &[(0, true), (1, false)],
                            (Type::Map(..), "replace") => &[(1, false)],
                            (Type::Map(..), "fill") => &[(0, false)],
                            _ => &[],
                        };
                        for &(i, key) in slots {
                            let c = if key { kc.clone() } else { vc.clone() };
                            if i < xs.len() && !c.is_none() {
                                let x = std::mem::replace(&mut xs[i], Expr::Const(Value::Null));
                                // Oracle: a `real` element (not `real?`) converts a value
                                // statically `integer`, in an array only; else `null` alone
                                // is refused.
                                let converts = matches!(ot, Type::Array(_))
                                    && args.get(i).is_some_and(|a| self.an.type_of(a) == Type::Int);
                                xs[i] = match c {
                                    Conv::Real(true) => x,
                                    Conv::Real(false) if !converts => {
                                        Expr::NonNull(Box::new(x), Conv::Real(false))
                                    }
                                    c => Expr::CheckElem(Box::new(x), c),
                                };
                            }
                        }
                    }
                }
                return (
                    Expr::Call(
                        Callee::Method(
                            Box::new(o),
                            name.name.clone(),
                            resolved,
                            *optional,
                            dynamic,
                        ),
                        xs,
                    ),
                    cost,
                );
            }
            _ => {}
        }
        if let ExprKind::Index { target, index, .. } = &callee.kind {
            let (t, tc) = self.expr(target);
            let (i, ic) = self.expr(index);
            let (xs, ac) = self.value_args(args);
            return (
                Expr::Call(Callee::Index(Box::new(t), Box::new(i)), xs),
                tc + ic + ac,
            );
        }
        let ret = match self.an.type_of(callee) {
            Type::Function(ft) => match ft.ret {
                Type::Int => Some(Conv::Int(false)),
                Type::Real => Some(Conv::Real(false)),
                Type::Bool => Some(Conv::Bool(false)),
                _ => None,
            },
            _ => None,
        };
        let (c, cc) = self.expr(callee);
        let (xs, ac) = match self.an.type_of(callee) {
            // Strict mode: a value statically a function with typed parameters converts
            // its arguments as a direct call (oracle).
            Type::Function(ft) if self.strict && !self.v1() => {
                let mut cost = 0;
                let mut xs = Vec::with_capacity(args.len());
                for (i, a) in args.iter().enumerate() {
                    let (x, c) = self.expr(a);
                    cost += c;
                    xs.push(match ft.params.get(i) {
                        Some(t) => self.arg_cast(x, t, a, i as u32),
                        None => x,
                    });
                }
                (xs, cost)
            }
            _ => self.value_args(args),
        };
        let call = Expr::Call(Callee::Value(Box::new(c)), xs);
        match ret {
            Some(conv) => (Expr::Unbox(Box::new(call), conv), cc + ac),
            None => (call, cc + ac),
        }
    }
}

/// The v5 method receiver kind of a static type.
pub(crate) fn receiver_of_type(t: &Type) -> Option<stdlib::Receiver> {
    match t {
        Type::Array(_) => Some(stdlib::Receiver::Array),
        Type::Map(..) => Some(stdlib::Receiver::Map),
        Type::Set(_) => Some(stdlib::Receiver::Set),
        Type::Str => Some(stdlib::Receiver::String),
        Type::Int | Type::Real | Type::Big => Some(stdlib::Receiver::Number),
        Type::Interval(_) => Some(stdlib::Receiver::Interval),
        _ => None,
    }
}

/// The file name reported by `getSourceFile()` for a snippet.
pub(crate) const SOURCE_FILE: &str = "/<snippet>";

fn is_call(e: &ast::Expr) -> bool {
    match &e.kind {
        ExprKind::Paren(inner) => is_call(inner),
        ExprKind::Call { .. } => true,
        _ => false,
    }
}

fn is_not(e: &ast::Expr) -> bool {
    matches!(
        e.kind,
        ExprKind::Unary {
            op: UnaryOp::Not | UnaryOp::NotKeyword,
            ..
        }
    )
}

fn body_is_bare_return(b: &ast::Body) -> bool {
    let s = match b {
        ast::Body::Single(s) => &**s,
        ast::Body::Block(b) if b.statements.len() == 1 => &b.statements[0],
        _ => return false,
    };
    matches!(&s.kind, StmtKind::Return(r) if r.value.is_none() && !r.optional)
}

/// An expression statement that the reference does not emit (operations §2.3).
fn is_eliminable_statement(e: &ast::Expr) -> bool {
    matches!(
        e.kind,
        ExprKind::Number(_)
            | ExprKind::String(_)
            | ExprKind::Bool(_)
            | ExprKind::Null
            | ExprKind::Ident(_)
            | ExprKind::Member { .. }
            | ExprKind::Index { .. }
            | ExprKind::Lambda(_)
            | ExprKind::Function(_)
            | ExprKind::This
    )
}

fn int_label(e: &ast::Expr) -> Option<i64> {
    match &e.kind {
        ExprKind::Number(n) => match n.value {
            ast::NumberValue::Integer(i) => Some(i),
            _ => None,
        },
        ExprKind::Unary {
            op: UnaryOp::Neg,
            operand,
            ..
        } => int_label(operand).map(|i| -i),
        ExprKind::Paren(inner) => int_label(inner),
        _ => None,
    }
}

/// The value of a scalar literal (number, string, boolean, null).
/// Whether a static type makes a bitwise operator a big-integer one: a big integer (nullable
/// included), or a union of integers, big integers and null with a big integer.
fn statically_big(t: &Type) -> bool {
    if t.without_null() == Type::Big {
        return true;
    }
    match t {
        Type::Union(ms) => {
            ms.contains(&Type::Big)
                && ms
                    .iter()
                    .all(|m| matches!(m, Type::Int | Type::Big | Type::Null))
        }
        _ => false,
    }
}

/// A type whose values may be big integers without being statically one: `any`, a union
/// with `big_integer`.
fn may_be_big(t: &Type) -> bool {
    match t {
        Type::Any => true,
        Type::Union(ms) => ms.iter().any(|m| m == &Type::Big || m == &Type::Any),
        _ => false,
    }
}

/// An operand of the integer form of a bitwise operator: read as 64 bits when it may hold a
/// big integer at run time.
fn low64(x: Expr, t: &Type) -> Expr {
    match t {
        Type::Int | Type::Real | Type::Bool | Type::Str | Type::Null => x,
        _ => Expr::Low64(Box::new(x)),
    }
}

pub(crate) fn literal_value(e: &ast::Expr) -> Option<Value> {
    match &e.kind {
        ExprKind::Number(n) => Some(match &n.value {
            ast::NumberValue::Integer(i) => Value::Int(*i),
            ast::NumberValue::Real(r) => Value::Real(*r),
            ast::NumberValue::BigInteger(s) => {
                let b: num_bigint::BigInt = s.parse().ok()?;
                Value::big(&leekscript_runtime::Ram::unlimited(), b).ok()?
            }
        }),
        ExprKind::String(s) => Some(Value::Str(LStr::from(s.value.as_str()))),
        ExprKind::Bool(b) => Some(Value::Bool(*b)),
        ExprKind::Null => Some(Value::Null),
        _ => None,
    }
}

fn value_type(v: &Value) -> Type {
    match v {
        Value::Null => Type::Null,
        Value::Bool(_) => Type::Bool,
        Value::Int(_) => Type::Int,
        Value::Real(_) => Type::Real,
        Value::Big(_) => Type::Big,
        Value::Str(_) => Type::Str,
        _ => Type::Any,
    }
}

/// A built-in class by name.
pub(crate) fn builtin_class(name: &str) -> Option<BuiltinClass> {
    BuiltinClass::ALL.iter().copied().find(|b| b.name() == name)
}

/// The conversion of a declared type.
pub(crate) fn conv_of(t: &Type) -> Conv {
    let nullable = t.can_be_null() && !t.is_any();
    let base = t.without_null();
    match base {
        Type::Int => Conv::Int(nullable),
        Type::Real => Conv::Real(nullable),
        Type::Bool => Conv::Bool(nullable),
        Type::Big => Conv::Big(nullable),
        Type::Str => Conv::Str(nullable),
        Type::Array(e) => Conv::Array(nullable, Box::new(conv_of(&e))),
        Type::Map(k, v) => Conv::Map(nullable, Box::new(conv_of(&k)), Box::new(conv_of(&v))),
        Type::Set(e) => Conv::Set(nullable, Box::new(conv_of(&e))),
        Type::Interval(_) => Conv::Interval(nullable),
        Type::Object => Conv::Object(nullable),
        Type::Function(_) => Conv::Function(nullable),
        Type::ClassValue(_) => Conv::ClassValue(nullable),
        Type::Instance(c) => Conv::Instance(nullable, c),
        Type::Null => Conv::Null,
        Type::Union(ms) => {
            let ms: Vec<Conv> = ms.iter().map(conv_of).collect();
            if ms.iter().any(|m| m.is_none() || *m == Conv::Null) {
                Conv::None
            } else {
                Conv::Union(nullable, ms)
            }
        }
        _ => Conv::None,
    }
}

/// Default value of a declared type (semantics §3.7): numbers 0, booleans false, strings
/// `""`, containers empty — represented by markers the interpreter instantiates.
pub(crate) fn default_of(t: &Type, _v5: bool) -> Value {
    match t {
        Type::Int => Value::Int(0),
        Type::Real => Value::Real(0.0),
        Type::Bool => Value::Bool(false),
        Type::Str => Value::from(""),
        Type::Big => {
            Value::big(&leekscript_runtime::Ram::unlimited(), 0.into()).unwrap_or(Value::Int(0))
        }
        Type::Union(_) => {
            if t.can_be_null() {
                Value::Null
            } else {
                // `integer | real` and similar: the first member's default.
                Value::Null
            }
        }
        _ => Value::Null,
    }
}

/// Default of a typed field without initialiser (semantics §6.8: numbers and booleans only in
/// v1–4; v5 the local default).
fn field_default(t: &Type, v5: bool) -> Value {
    match t {
        Type::Int | Type::Real | Type::Bool | Type::Big => default_of(t, v5),
        _ if v5 => default_of(t, v5),
        _ => Value::Null,
    }
}

/// Conversion of an inferred type (strict-mode untyped variables, typed by their
/// initialiser): a single type is enforced as a declared one, without content checks; a
/// union or an unknown type is not converted.
fn inferred_conv(t: &Type) -> Conv {
    match t {
        Type::Int => Conv::Int(false),
        Type::Real => Conv::Real(false),
        Type::Bool => Conv::Bool(false),
        Type::Big => Conv::Big(false),
        Type::Str
        | Type::Array(_)
        | Type::Map(..)
        | Type::Set(_)
        | Type::Interval(_)
        | Type::Object
        | Type::Function(_)
        | Type::ClassValue(_)
        | Type::Instance(_) => strip_content(conv_of(t)),
        _ => Conv::None,
    }
}

/// A container conversion letting `null` through: a v5 content check of a value about to
/// be converted to a slot (the slot's conversion decides about `null`, logging it at the
/// slot's site), the elements given to a `for … in` variable.
fn nullable_container(c: Conv) -> Conv {
    match c {
        Conv::Array(_, e) => Conv::Array(true, e),
        Conv::Set(_, e) => Conv::Set(true, e),
        Conv::Map(_, k, v) => Conv::Map(true, k, v),
        c => c,
    }
}

/// The cast applied when reading an element of a typed container (scalars only).
fn read_check(elem: &Conv, containers: bool) -> Conv {
    match elem {
        Conv::Int(_) | Conv::Real(_) | Conv::Bool(_) | Conv::Str(_) | Conv::Big(_) => {
            let mut c = elem.clone();
            set_nullable(&mut c);
            c
        }
        // Oracle: a container element must still be one of the declared kind (`null` passes,
        // the contents are not checked).
        Conv::Array(..) if containers => Conv::Array(true, Box::new(Conv::None)),
        Conv::Map(..) if containers => Conv::Map(true, Box::new(Conv::None), Box::new(Conv::None)),
        Conv::Set(..) if containers => Conv::Set(true, Box::new(Conv::None)),
        _ => Conv::None,
    }
}

fn set_nullable(c: &mut Conv) {
    match c {
        Conv::Int(n) | Conv::Real(n) | Conv::Bool(n) | Conv::Big(n) | Conv::Str(n) => *n = true,
        _ => {}
    }
}

/// Removes the v5 element (content) checks of a conversion.
pub(crate) fn strip_content(c: Conv) -> Conv {
    match c {
        Conv::Array(n, _) => Conv::Array(n, Box::new(Conv::None)),
        Conv::Set(n, _) => Conv::Set(n, Box::new(Conv::None)),
        Conv::Map(n, ..) => Conv::Map(n, Box::new(Conv::None), Box::new(Conv::None)),
        c => c,
    }
}

/// Converts the elements of a literal container to the element type of `target`.
fn convert_literal(x: Expr, target: &Type, v5: bool) -> Expr {
    let base = target.without_null();
    // Oracle (bcc97d9): v1–4 keep the integers of a literal stored as `real` elements; v5
    // converts them, in nested literals too.
    let elem = |e: &Type| scalar_elem(e) && (v5 || !matches!(e.without_null(), Type::Real));
    let item = |i: Expr, e: &Type| -> Expr {
        if elem(e) {
            let mut c = conv_of(e);
            // Oracle: a literal `null` element stays null (`Map<integer, integer> m = [1: null]`).
            set_nullable(&mut c);
            Expr::Cast(Box::new(i), c)
        } else if v5 {
            convert_literal(i, e, v5)
        } else {
            i
        }
    };
    match (x, &base) {
        (Expr::Array(items), Type::Array(e)) => {
            Expr::Array(items.into_iter().map(|i| item(i, e)).collect())
        }
        // v5 `new Array(n, value)` stored into a typed array (LeekScript 6b920ba): the value is
        // converted (`integer`, `real`, `big_integer`) or refused when null, as in a literal.
        (Expr::Call(Callee::NewBuiltin(BuiltinClass::Array), mut xs), Type::Array(e))
            if v5 && xs.len() == 2 =>
        {
            let value = xs.pop().unwrap_or(Expr::Const(Value::Null));
            xs.push(sized_array_element(value, e));
            Expr::Call(Callee::NewBuiltin(BuiltinClass::Array), xs)
        }
        // Oracle: v5 map literals keep the integers of `real` values (`[1: 3]` stays 3).
        (Expr::Map(entries), Type::Map(_, v)) if v5 && v.without_null() == Type::Real => {
            Expr::Map(entries)
        }
        (Expr::Map(entries), Type::Map(_, v)) => {
            Expr::Map(entries.into_iter().map(|(k, i)| (k, item(i, v))).collect())
        }
        (x, _) => x,
    }
}

/// The value of a v5 `new Array(n, value)` stored as an element of type `e`: an `integer`
/// or `real` element converts it (null refused), a `big_integer` element converts it (null
/// kept), another non-nullable element type refuses null.
fn sized_array_element(value: Expr, e: &Type) -> Expr {
    match e {
        Type::Int | Type::Real => Expr::Cast(Box::new(value), conv_of(e)),
        t if t.without_null() == Type::Big => Expr::Cast(Box::new(value), Conv::Big(true)),
        t if t.is_any() || t.can_be_null() || matches!(t, Type::Empty) => value,
        t => Expr::NonNull(Box::new(value), strip_content(conv_of(t))),
    }
}

fn scalar_elem(t: &Type) -> bool {
    matches!(
        t.without_null(),
        Type::Int | Type::Real | Type::Bool | Type::Big
    )
}

/// Whether a conversion includes element (content) checks.
fn has_content(c: &Conv) -> bool {
    match c {
        Conv::Array(_, e) | Conv::Set(_, e) => !e.is_none(),
        Conv::Map(_, k, v) => !k.is_none() || !v.is_none(),
        _ => false,
    }
}

fn is_null_literal(e: &ast::Expr) -> bool {
    match &e.kind {
        ExprKind::Null => true,
        ExprKind::Paren(inner) => is_null_literal(inner),
        _ => false,
    }
}
