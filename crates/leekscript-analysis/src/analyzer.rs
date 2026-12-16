//! The analysis walk: scopes, resolution, types and diagnostics (spec syntax §7, §9).

use std::collections::{HashMap, HashSet};

use leekscript_host::{ConstValue, FunctionLookup, HostFunction, HostType, ManifestIndex};
use leekscript_runtime::stdlib::{self, Lookup};
use leekscript_syntax::ast::*;
use leekscript_syntax::{Diagnostic, ErrorCode, Severity, Span};

mod enums;
pub(crate) mod purity;

use crate::signatures;
use crate::types::{ArithOp, Cast, ClassRef, FnType, Type, arith_result, numeric_castable};
use crate::*;

/// Program-level names (main block): built-in classes, user classes, functions, globals.
#[derive(Debug, Clone, Copy)]
enum ProgName {
    Builtin(&'static str),
    Class(ClassId),
    Function(FuncId),
    Global(GlobalId),
}

struct Scope {
    vars: Vec<(String, VarId)>,
}

#[derive(Clone)]
struct FCtx {
    func: FuncId,
    /// Index of this function's first scope in `scopes`.
    scope_base: usize,
    kind: FuncKind,
}

/// Class context of the code being analysed.
#[derive(Clone, Copy)]
struct ClassCtx {
    class: ClassId,
    is_static: bool,
    in_constructor: bool,
}

/// Language constants known to the analysis (stdlib §14.2).
pub(crate) const CONSTANTS: &[&str] = &[
    "PI",
    "E",
    "Infinity",
    "NaN",
    "SORT_ASC",
    "SORT_DESC",
    "COLOR_RED",
    "COLOR_GREEN",
    "COLOR_BLUE",
    "TYPE_NULL",
    "TYPE_NUMBER",
    "TYPE_BOOLEAN",
    "TYPE_STRING",
    "TYPE_ARRAY",
    "TYPE_FUNCTION",
    "TYPE_CLASS",
    "TYPE_OBJECT",
    "TYPE_MAP",
    "TYPE_SET",
    "TYPE_INTERVAL",
    "INSTRUCTIONS_LIMIT",
    "OPERATIONS_LIMIT",
    "CELL_EMPTY",
    "CELL_PLAYER",
    "CELL_OBSTACLE",
];

/// Language constants of v5 only (stdlib §14.2): before, the names are free.
pub(crate) const V5_CONSTANTS: &[&str] = &[
    "COLOR_BLACK",
    "COLOR_WHITE",
    "COLOR_GRAY",
    "COLOR_YELLOW",
    "COLOR_CYAN",
    "COLOR_MAGENTA",
    "COLOR_ORANGE",
    "COLOR_PURPLE",
    "COLOR_PINK",
    "COLOR_BROWN",
];

pub(crate) struct Analyzer<'s> {
    src: &'s str,
    version: u32,
    strict: bool,
    pre: Vec<Diagnostic>,
    diags: Vec<Diagnostic>,
    /// Each ternary's nesting depth through its branches (`CODE_TOO_LARGE` past 64).
    ternary_depth: HashMap<NodeId, u32>,
    out: Analysis,
    scopes: Vec<Scope>,
    fstack: Vec<FCtx>,
    class_ctx: Option<ClassCtx>,
    prog: HashMap<String, ProgName>,
    /// Globals declared (executed) so far in the main block, for nothing but bookkeeping.
    deprecated_vars: Vec<VarId>,
    deprecated_globals: Vec<GlobalId>,
    /// Annotations of the variables (by id) for `@unused`.
    unused_ok_vars: Vec<VarId>,
    unused_ok_globals: Vec<GlobalId>,
    /// Expected return type stack (`None` = no check).
    ret_stack: Vec<Option<Type>>,
    /// Types returned by the named function being analysed (v5 inference).
    returned: Vec<Vec<Type>>,
    /// The member expression being analysed is the callee of a call.
    method_callee: bool,
    /// The static field being checked is called (`A.f()`).
    static_call_access: bool,
    /// Functions sharing a name (v5 overloading).
    overloads: HashMap<String, Vec<FuncId>>,
    /// Host functions and constants.
    host: Option<&'s ManifestIndex<'s>>,
    /// Resolves literal file paths (none: every one is `FILE_NOT_FOUND`).
    files: Option<&'s mut crate::FileArgResolver<'s>>,
    /// Flow narrowings in force (innermost last), keyed by [`Analyzer::narrow_key`].
    narrowings: Vec<Vec<(String, Type)>>,
    /// Facts deciding the map-entry narrowings ([`EntryFacts`]).
    entry_facts: EntryFacts,
    /// Flow mode (editor diagnostics, not the reference compiler's): more narrowing forms,
    /// narrowing by assignment, in loops, and widening at join points.
    flow: bool,
    /// Flow mode: the narrowing keys forgotten so far (assignments), in order.
    forgotten: Vec<String>,
    /// v5 type guards (`-> p is T`): the guarded parameter's index and type.
    guards: HashMap<FuncId, (usize, Type)>,
    /// Name spans of variables, globals and named functions (unused warnings).
    name_spans: HashMap<(u8, usize), Span>,
    /// v5 generic functions: the type variable of the return type and of each parameter.
    generic_fns: HashMap<FuncId, GenericSig>,
    /// v5 generic classes: the type variable of each field typed by one, and of each
    /// constructor parameter (by constructor arity range).
    generic_classes: HashMap<ClassId, GenericClass>,
    /// `@pure` facts.
    purity: purity::Purity,
    /// v5 enums known for declarations.
    enums: enums::EnumState,
}

/// Type variables of a generic signature: return type and parameters (`None`: not a bare type
/// variable).
#[derive(Debug, Clone, Default)]
struct GenericSig {
    ret: Option<String>,
    params: Vec<Option<String>>,
}

/// Type variables of a generic class.
#[derive(Debug, Clone, Default)]
struct GenericClass {
    fields: HashMap<String, String>,
    ctors: Vec<(usize, usize, Vec<Option<String>>)>,
}

/// The type variable a type expression is, if it is exactly one of `vars`.
fn type_var(t: Option<&TypeExpr>, vars: &[Ident]) -> Option<String> {
    match &t?.kind {
        TypeKind::Named(n) if vars.iter().any(|v| v.name == *n) => Some(n.clone()),
        _ => None,
    }
}

/// The argument type bound to type variable `var` by a call with argument types `args`.
fn bind_type_var(var: &str, params: &[Option<String>], args: &[Type]) -> Option<Type> {
    params
        .iter()
        .zip(args)
        .find(|(p, _)| p.as_deref() == Some(var))
        .map(|(_, a)| a.clone())
        .filter(|a| !a.is_any())
}

/// The analysis type of a host type.
pub(crate) fn host_type(t: &HostType) -> Type {
    match t {
        HostType::Any => Type::Any,
        HostType::Void => Type::Void,
        HostType::Null => Type::Null,
        HostType::Bool => Type::Bool,
        HostType::Int => Type::Int,
        HostType::Real => Type::Real,
        HostType::Number => Type::union(vec![Type::Int, Type::Real]),
        HostType::String => Type::Str,
        HostType::Function => Type::any_function(),
        HostType::Array(e) => Type::Array(Box::new(host_type(e))),
        HostType::Map(k, v) => Type::Map(Box::new(host_type(k)), Box::new(host_type(v))),
        HostType::Union(ms) => Type::union(ms.iter().map(host_type).collect()),
    }
}

fn host_fn_type(f: &HostFunction) -> Type {
    Type::Function(Box::new(FnType {
        params: f.params.iter().map(|p| host_type(&p.ty)).collect(),
        min: f.min(),
        max: f.max(),
        ret: host_type(&f.ret),
    }))
}

impl<'s> Analyzer<'s> {
    pub(crate) fn new(src: &'s str, version: u32, strict: bool) -> Self {
        Analyzer {
            src,
            version,
            strict,
            pre: Vec::new(),
            diags: Vec::new(),
            ternary_depth: HashMap::new(),
            out: Analysis::default(),
            scopes: Vec::new(),
            narrowings: vec![Vec::new()],
            entry_facts: EntryFacts::default(),
            flow: false,
            forgotten: Vec::new(),
            guards: HashMap::new(),
            generic_fns: HashMap::new(),
            name_spans: HashMap::new(),
            generic_classes: HashMap::new(),
            fstack: Vec::new(),
            class_ctx: None,
            prog: HashMap::new(),
            deprecated_vars: Vec::new(),
            deprecated_globals: Vec::new(),
            unused_ok_vars: Vec::new(),
            unused_ok_globals: Vec::new(),
            ret_stack: Vec::new(),
            returned: Vec::new(),
            method_callee: false,
            overloads: HashMap::new(),
            static_call_access: false,
            host: None,
            files: None,
            purity: purity::Purity::default(),
            enums: enums::EnumState::default(),
        }
    }

    /// Sets the host functions and constants.
    /// Flow mode: see [`crate::analyze_flow`].
    pub(crate) fn with_flow(mut self, flow: bool) -> Self {
        self.flow = flow;
        self
    }

    /// Sets the resolver of literal file paths.
    pub(crate) fn with_files(mut self, files: &'s mut crate::FileArgResolver<'s>) -> Self {
        self.files = Some(files);
        self
    }

    pub(crate) fn with_host(mut self, host: &'s ManifestIndex<'s>) -> Self {
        self.host = Some(host);
        self
    }

    /// Whether some version of the host has a function of that name.
    fn host_has_function(&self, name: &str) -> bool {
        self.host.is_some_and(|h| h.has_function(name))
    }

    /// The host function of that name in this version.
    fn host_function(&self, name: &str) -> FunctionLookup<'s> {
        match self.host {
            Some(h) => h.function(name, self.version as u8),
            None => FunctionLookup::Unknown,
        }
    }

    /// The type of a host constant available in this version.
    fn host_constant(&self, name: &str) -> Option<Type> {
        let c = self.host?.constant(name, self.version as u8)?;
        Some(match c.value {
            ConstValue::Int(_) => Type::Int,
            ConstValue::Real(_) => Type::Real,
            ConstValue::String(_) => Type::Str,
        })
    }

    fn v5(&self) -> bool {
        self.version >= 5
    }

    fn text(&self, span: Span) -> String {
        self.src
            .get(span.range())
            .map(str::to_string)
            .unwrap_or_default()
    }

    // -----------------------------------------------------------------------------------------
    // Diagnostics

    fn pre_err(&mut self, code: ErrorCode, span: Span, params: Vec<String>) {
        self.pre
            .push(Diagnostic::error(code, span).with_params(params));
    }

    fn pre_warn(&mut self, code: ErrorCode, span: Span, params: Vec<String>) {
        self.pre
            .push(Diagnostic::warning(code, span).with_params(params));
    }

    fn err(&mut self, code: ErrorCode, span: Span, params: Vec<String>) {
        self.diags
            .push(Diagnostic::error(code, span).with_params(params));
    }

    fn warn(&mut self, code: ErrorCode, span: Span, params: Vec<String>) {
        self.diags
            .push(Diagnostic::warning(code, span).with_params(params));
    }

    fn diag(&mut self, error: bool, code: ErrorCode, span: Span, params: Vec<String>) {
        self.diags.push(Diagnostic {
            code,
            severity: if error {
                Severity::Error
            } else {
                Severity::Warning
            },
            span,
            params,
        });
    }

    fn ty(&self, t: &Type) -> String {
        t.display(&self.out)
    }

    // -----------------------------------------------------------------------------------------
    // Entry

    pub(crate) fn run(mut self, program: &Program) -> Analysis {
        self.out.strict_container_elements = self.strict && self.v5();
        self.entry_facts = EntryFacts::scan(&program.statements);
        // Main function.
        self.new_func(FuncKind::Main, String::new(), None);
        self.register(program);
        if self.v5() {
            self.collect_reassigned(&program.statements);
        }
        self.begin_purity();
        self.fstack.push(FCtx {
            func: 0,
            scope_base: 0,
            kind: FuncKind::Main,
        });
        self.scopes.push(Scope { vars: Vec::new() });
        self.ret_stack.push(None);
        // Classes, then functions, then the main body (spec syntax §7.2).
        let top = top_level(&program.statements);
        for s in &top {
            if let StmtKind::Class(c) = &s.kind {
                self.analyze_class(c);
            }
        }
        for s in &top {
            if let StmtKind::Function(f) = &s.kind {
                self.analyze_function(f);
            }
        }
        self.stmts(&program.statements);
        self.end_scope();
        self.end_purity();
        // Unused globals and functions (strict, end of the main block).
        if self.strict {
            for g in 0..self.out.globals.len() {
                let info = &self.out.globals[g];
                if info.uses == 0
                    && !info.name.starts_with('_')
                    && !self.unused_ok_globals.contains(&g)
                {
                    let name = info.name.clone();
                    let span = self.name_span(NAME_GLOBAL, g);
                    self.warn(ErrorCode::UnusedVariable, span, vec![name]);
                }
            }
            for f in 1..self.out.funcs.len() {
                let info = &self.out.funcs[f];
                if info.kind == FuncKind::Named
                    && info.uses == 0
                    && !info.name.starts_with('_')
                    && !info.annotations.iter().any(|a| a == "unused")
                {
                    let name = info.name.clone();
                    let span = self.name_span(NAME_FUNC, f);
                    self.warn(ErrorCode::UnusedFunction, span, vec![name]);
                }
            }
        }
        let mut diagnostics = self.pre;
        diagnostics.extend(self.diags);
        self.out.diagnostics = diagnostics;
        self.out
    }

    fn new_func(&mut self, kind: FuncKind, name: String, parent: Option<FuncId>) -> FuncId {
        self.out.funcs.push(FuncInfo {
            kind,
            name,
            parent,
            params: Vec::new(),
            slots: 0,
            captures: Vec::new(),
            ret: Type::Any,
            ret_declared: false,
            min_args: 0,
            max_args: 0,
            annotations: Vec::new(),
            uses: 0,
        });
        self.out.funcs.len() - 1
    }

    // -----------------------------------------------------------------------------------------
    // Registration (hoisting)

    fn register(&mut self, program: &Program) {
        let top = top_level(&program.statements);
        // Built-in classes.
        for &b in types::BUILTIN_CLASSES {
            if types::is_builtin_class(b, self.version) {
                self.prog.insert(b.to_string(), ProgName::Builtin(b));
            }
        }
        // User classes.
        for s in &top {
            if let StmtKind::Class(c) = &s.kind {
                let id = self.out.classes.len();
                let init_func = self.out.funcs.len();
                self.new_func(FuncKind::Method(id), "<init>".into(), None);
                let static_init_func =
                    self.new_func(FuncKind::StaticMethod(id), "<static>".into(), None);
                self.out.classes.push(ClassInfo {
                    name: c.name.name.clone(),
                    parent: None,
                    builtin_parent: None,
                    fields: Vec::new(),
                    static_fields: Vec::new(),
                    methods: Vec::new(),
                    static_methods: Vec::new(),
                    constructors: Vec::new(),
                    init_func,
                    static_init_func,
                    enum_info: c.is_enum().then(EnumInfo::default),
                });
                self.out.class_names.insert(c.name.name.clone(), id);
                self.prog.insert(c.name.name.clone(), ProgName::Class(id));
            }
        }
        // Functions.
        for s in &top {
            if let StmtKind::Function(f) = &s.kind {
                let id = self.new_func(FuncKind::Named, f.name.name.clone(), None);
                self.out.func_nodes.insert(NodeId::of(&**f), id);
                self.name_spans.insert((NAME_FUNC, id), f.name.span);
                if !f.type_params.is_empty() {
                    let ret = match &f.ret {
                        Some(ReturnSpec::Type(t)) => type_var(Some(t), &f.type_params),
                        _ => None,
                    };
                    let params = f
                        .params
                        .iter()
                        .map(|p| type_var(p.ty.as_ref(), &f.type_params))
                        .collect();
                    self.generic_fns.insert(id, GenericSig { ret, params });
                }
                let (min, max) = arity(&f.params);
                let info = &mut self.out.funcs[id];
                info.min_args = min;
                info.max_args = max;
                info.annotations = f.annotations.iter().map(|a| a.name.name.clone()).collect();
                if !self.out.function_names.contains_key(&f.name.name) {
                    self.out.function_names.insert(f.name.name.clone(), id);
                }
                self.overloads
                    .entry(f.name.name.clone())
                    .or_default()
                    .push(id);
                self.prog
                    .insert(f.name.name.clone(), ProgName::Function(id));
            }
        }
        // v5 module variables (`export var x`) behave like globals.
        for st in &program.statements {
            if let StmtKind::Export(ExportDecl::Decl(inner)) = &st.kind
                && let StmtKind::Var(v) = &inner.kind
            {
                let declared = match &v.kind {
                    DeclKind::Typed(t) => Some(self.type_of_expr(t)),
                    DeclKind::Var(_) => None,
                };
                for item in &v.items {
                    let id = self.out.globals.len();
                    self.out.globals.push(GlobalInfo {
                        name: item.name.name.clone(),
                        declared: declared.clone(),
                        ty: declared.clone().unwrap_or(Type::Any),
                        uses: 0,
                    });
                    self.unused_ok_globals.push(id);
                    self.out.global_decls.insert(NodeId::of(item), id);
                    self.name_spans.insert((NAME_GLOBAL, id), item.name.span);
                    self.prog
                        .insert(item.name.name.clone(), ProgName::Global(id));
                }
            }
        }
        // Globals.
        for s in &top {
            if let StmtKind::Global(g) = &s.kind {
                for item in &g.items {
                    if self.prog_global(&item.name.name).is_some() {
                        // Duplicate: reported by the parser's first pass.
                        let id = self.prog_global(&item.name.name).unwrap_or(0);
                        self.out.global_decls.insert(NodeId::of(item), id);
                        self.name_spans.insert((NAME_GLOBAL, id), item.name.span);
                        continue;
                    }
                    let id = self.out.globals.len();
                    self.out.globals.push(GlobalInfo {
                        name: item.name.name.clone(),
                        declared: None,
                        ty: Type::Any,
                        uses: 0,
                    });
                    if g.annotations.iter().any(|a| a.name.name == "deprecated") {
                        self.deprecated_globals.push(id);
                    }
                    if g.annotations.iter().any(|a| a.name.name == "unused") {
                        self.unused_ok_globals.push(id);
                    }
                    self.out.global_decls.insert(NodeId::of(item), id);
                    self.name_spans.insert((NAME_GLOBAL, id), item.name.span);
                    self.prog
                        .insert(item.name.name.clone(), ProgName::Global(id));
                }
            }
        }
        // v1–3: a plain assignment to a function name turns it into a variable for the whole
        // program (legacy spec §1.5.4), initialised with the function.
        if self.version < 4 {
            let mut names = Vec::new();
            collect_function_assignments(&program.statements, &mut names);
            names.sort();
            names.dedup();
            for name in names {
                let target = match self.prog.get(&name).copied() {
                    Some(ProgName::Function(f)) => Redefined::Function(f),
                    Some(_) => continue,
                    None if stdlib::FUNCTIONS.iter().any(|d| d.name == name)
                        || self.host_has_function(&name) =>
                    {
                        Redefined::System(name.clone())
                    }
                    None => continue,
                };
                let id = self.out.globals.len();
                self.out.globals.push(GlobalInfo {
                    name: name.clone(),
                    declared: None,
                    ty: Type::Any,
                    uses: 0,
                });
                self.unused_ok_globals.push(id);
                self.prog.insert(name, ProgName::Global(id));
                self.out.redefined.push((id, target));
            }
        }
        // Class parents, then members (types may refer to any class).
        for s in &top {
            if let StmtKind::Class(c) = &s.kind {
                let id = self.out.class_names[&c.name.name];
                if let Some(p) = &c.extends {
                    match self.prog.get(&p.name).copied() {
                        Some(ProgName::Class(pid)) if self.out.classes[pid].enum_info.is_some() => {
                            let pname = self.out.classes[pid].name.clone();
                            self.pre_err(ErrorCode::EnumRestricted, p.span, vec![pname]);
                        }
                        Some(ProgName::Class(pid)) => {
                            // Cycle check (spec syntax §7.7 rule 2).
                            let mut cur = Some(pid);
                            let mut cycle = false;
                            let mut guard = 0;
                            while let Some(x) = cur {
                                if x == id {
                                    cycle = true;
                                    break;
                                }
                                guard += 1;
                                if guard > 100 {
                                    break;
                                }
                                cur = self.out.classes[x].parent;
                            }
                            if cycle {
                                self.pre_err(ErrorCode::ExtendsLoop, p.span, vec![]);
                            } else {
                                self.out.classes[id].parent = Some(pid);
                            }
                        }
                        Some(ProgName::Builtin(b)) => {
                            self.out.classes[id].builtin_parent = Some(b.to_string());
                        }
                        _ => {
                            self.pre_err(
                                ErrorCode::UnknownVariableOrFunction,
                                p.span,
                                vec![p.name.clone()],
                            );
                        }
                    }
                }
            }
        }
        // Enum constants first: their base type types the members of every class.
        for s in &top {
            if let StmtKind::Class(c) = &s.kind
                && let Some(k) = &c.enum_constants
            {
                let id = self.out.class_names[&c.name.name];
                self.register_enum(c, id, k);
            }
        }
        for s in &top {
            if let StmtKind::Class(c) = &s.kind {
                let id = self.out.class_names[&c.name.name];
                self.register_members(c, id);
            }
        }
        // Function signatures (types may refer to classes).
        for s in &top {
            if let StmtKind::Function(f) = &s.kind {
                let id = self.out.func_nodes[&NodeId::of(&**f)];
                let ret = match &f.ret {
                    Some(ReturnSpec::Type(t)) => Some(self.type_of_expr(t)),
                    Some(ReturnSpec::Guard { param, ty }) => {
                        if let Some(i) = f.params.iter().position(|p| p.name.name == param.name) {
                            let t = self.type_of_expr(ty);
                            self.guards.insert(id, (i, t));
                        }
                        Some(Type::Bool)
                    }
                    None => None,
                };
                if let Some(r) = ret {
                    self.out.funcs[id].ret = r;
                    self.out.funcs[id].ret_declared = true;
                }
                if let Some(e) = self.enum_of_return(f.ret.as_ref()) {
                    self.enums.returns.insert(id, e);
                }
            }
            if let StmtKind::Global(g) = &s.kind
                && let Some(t) = &g.ty
            {
                let ty = self.type_of_expr(t);
                if let Some(e) = self.enum_of_type(Some(t)) {
                    for item in &g.items {
                        if let Some(&id) = self.out.global_decls.get(&NodeId::of(item)) {
                            self.enums.globals.insert(id, e);
                        }
                    }
                }
                for item in &g.items {
                    if let Some(&id) = self.out.global_decls.get(&NodeId::of(item)) {
                        self.out.globals[id].declared = Some(ty.clone());
                        self.out.globals[id].ty = ty.clone();
                    }
                }
            }
        }
        // Oracle (upstream 15e4355, docs/v5.md): in v5 strict, a global whose value is simple
        // (literals, non-empty arrays, `+ - * /`, globals typed so before) has its type before
        // the functions are analysed.
        if self.v5() && self.strict {
            let mut early: HashSet<GlobalId> = HashSet::new();
            for s in &top {
                let StmtKind::Global(g) = &s.kind else {
                    continue;
                };
                if g.ty.is_some() {
                    continue;
                }
                for item in &g.items {
                    let (Some(init), Some(&id)) =
                        (&item.init, self.out.global_decls.get(&NodeId::of(item)))
                    else {
                        continue;
                    };
                    if let Some(t) = self.simple_type(init, &early) {
                        self.out.globals[id].ty = t;
                        early.insert(id);
                    }
                }
            }
        }
    }

    /// The type of a simple global value (see `register`), `None` when it is not simple.
    fn simple_type(&self, e: &Expr, early: &HashSet<GlobalId>) -> Option<Type> {
        match &e.kind {
            ExprKind::Paren(inner) => self.simple_type(inner, early),
            ExprKind::Number(n) => Some(match n.value {
                NumberValue::Integer(_) => Type::Int,
                NumberValue::Real(_) => Type::Real,
                NumberValue::BigInteger(_) => Type::Big,
            }),
            ExprKind::String(_) => Some(Type::Str),
            ExprKind::Bool(_) => Some(Type::Bool),
            ExprKind::Unary {
                op: UnaryOp::Neg,
                operand,
                ..
            } => {
                let t = self.simple_type(operand, early)?;
                matches!(t, Type::Int | Type::Real | Type::Big).then_some(t)
            }
            ExprKind::Array(items) if !items.is_empty() => {
                let ts = items
                    .iter()
                    .map(|i| self.simple_type(i, early))
                    .collect::<Option<Vec<_>>>()?;
                Some(Type::Array(Box::new(Type::union(ts))))
            }
            ExprKind::Binary {
                op: op @ (BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div),
                left,
                right,
                ..
            } => {
                let a = self.simple_type(left, early)?;
                let b = self.simple_type(right, early)?;
                let op = match op {
                    BinaryOp::Add => ArithOp::Add,
                    BinaryOp::Sub => ArithOp::Sub,
                    BinaryOp::Mul => ArithOp::Mul,
                    _ => ArithOp::Div,
                };
                let t = arith_result(op, &a, &b);
                (!t.is_any()).then_some(t)
            }
            ExprKind::Ident(n) => {
                let g = self.prog_global(n)?;
                early.contains(&g).then(|| self.out.globals[g].ty.clone())
            }
            _ => None,
        }
    }

    fn prog_global(&self, name: &str) -> Option<GlobalId> {
        match self.prog.get(name) {
            Some(ProgName::Global(g)) => Some(*g),
            _ => None,
        }
    }

    fn register_members(&mut self, c: &ClassDecl, id: ClassId) {
        let v4 = self.version >= 4;
        if !c.type_params.is_empty() {
            let mut g = GenericClass::default();
            for m in &c.members {
                match &m.kind {
                    MemberKind::Field { ty, name, .. } if m.static_span.is_none() => {
                        if let Some(v) = type_var(ty.as_ref(), &c.type_params) {
                            g.fields.insert(name.name.clone(), v);
                        }
                    }
                    MemberKind::Constructor { params, .. } => {
                        let (min, max) = arity(params);
                        let vars = params
                            .iter()
                            .map(|p| type_var(p.ty.as_ref(), &c.type_params))
                            .collect();
                        g.ctors.push((min, max, vars));
                    }
                    _ => {}
                }
            }
            self.generic_classes.insert(id, g);
        }
        let mut ctor_ranges: Vec<(usize, usize)> = Vec::new();
        for (i, m) in c.members.iter().enumerate() {
            if c.is_enum() && !matches!(m.kind, MemberKind::Method { .. }) {
                // ENUM_RESTRICTED, reported with the constants.
                continue;
            }
            let access = m.access.map_or(Access::Public, |a| a.0);
            let is_static = m.static_span.is_some();
            let is_final = m.final_span.is_some();
            match &m.kind {
                MemberKind::Field { ty, name, .. } => {
                    let declared = ty.as_ref().map(|t| self.type_of_expr(t));
                    let info = FieldInfo {
                        name: name.name.clone(),
                        declared,
                        access,
                        is_final,
                        member: i,
                    };
                    let cls = &self.out.classes[id];
                    let exists = if is_static {
                        cls.static_fields.iter().any(|f| f.name == name.name)
                            || cls.static_methods.iter().any(|f| f.name == name.name)
                    } else {
                        cls.fields.iter().any(|f| f.name == name.name)
                            || cls.methods.iter().any(|f| f.name == name.name)
                    };
                    if exists {
                        self.pre_err(
                            ErrorCode::FieldAlreadyExists,
                            name.span,
                            vec![name.name.clone()],
                        );
                        continue;
                    }
                    if is_static {
                        self.out.classes[id].static_fields.push(info);
                    } else {
                        self.out.classes[id].fields.push(info);
                    }
                }
                MemberKind::Method {
                    ret, name, params, ..
                } => {
                    let kind = if is_static {
                        FuncKind::StaticMethod(id)
                    } else {
                        FuncKind::Method(id)
                    };
                    let f = self.new_func(kind, name.name.clone(), None);
                    self.out.func_nodes.insert(NodeId::of(m), f);
                    let (min, max) = arity(params);
                    self.out.funcs[f].min_args = min;
                    self.out.funcs[f].max_args = max;
                    self.out.funcs[f].annotations =
                        m.annotations.iter().map(|a| a.name.name.clone()).collect();
                    if let Some(r) = ret {
                        let t = self.type_of_expr(r);
                        self.out.funcs[f].ret = t;
                        self.out.funcs[f].ret_declared = true;
                        if let Some(e) = self.enum_of_type(Some(r)) {
                            self.enums.returns.insert(f, e);
                        }
                    }
                    // Duplicates (spec syntax §9.3 rule 2).
                    let cls = &self.out.classes[id];
                    let other_kind = if is_static {
                        &cls.methods
                    } else {
                        &cls.static_methods
                    };
                    let same_kind = if is_static {
                        &cls.static_methods
                    } else {
                        &cls.methods
                    };
                    if other_kind.iter().any(|x| x.name == name.name) {
                        self.pre_err(ErrorCode::DuplicatedMethod, name.span, vec![]);
                    } else if same_kind
                        .iter()
                        .any(|x| x.name == name.name && x.min <= max && min <= x.max)
                    {
                        if v4 {
                            self.pre_err(ErrorCode::DuplicatedMethod, name.span, vec![]);
                        } else {
                            self.pre_warn(ErrorCode::DuplicatedMethod, name.span, vec![]);
                        }
                    }
                    let info = MethodInfo {
                        name: name.name.clone(),
                        access,
                        func: f,
                        min,
                        max,
                        member: i,
                    };
                    if is_static {
                        self.out.classes[id].static_methods.push(info);
                    } else {
                        self.out.classes[id].methods.push(info);
                    }
                }
                MemberKind::Constructor { params, .. } => {
                    let f = self.new_func(FuncKind::Constructor(id), "constructor".into(), None);
                    self.out.func_nodes.insert(NodeId::of(m), f);
                    let (min, max) = arity(params);
                    self.out.funcs[f].min_args = min;
                    self.out.funcs[f].max_args = max;
                    self.out.funcs[f].ret = Type::Void;
                    if ctor_ranges.iter().any(|&(a, b)| a <= max && min <= b) {
                        if v4 {
                            self.pre_err(ErrorCode::DuplicatedConstructor, c.name.span, vec![]);
                        } else {
                            self.pre_warn(ErrorCode::DuplicatedConstructor, c.name.span, vec![]);
                        }
                    }
                    ctor_ranges.push((min, max));
                    self.out.classes[id].constructors.push(MethodInfo {
                        name: "constructor".into(),
                        access,
                        func: f,
                        min,
                        max,
                        member: i,
                    });
                }
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Types

    pub(crate) fn type_of_expr(&mut self, t: &TypeExpr) -> Type {
        match &t.kind {
            TypeKind::Null => Type::Null,
            TypeKind::Named(n) => self.named_type(n),
            TypeKind::Array(e) => Type::Array(Box::new(
                e.as_ref().map_or(Type::Any, |e| self.type_of_expr(e)),
            )),
            TypeKind::Set(e) => Type::Set(Box::new(
                e.as_ref().map_or(Type::Any, |e| self.type_of_expr(e)),
            )),
            TypeKind::Map(kv) => match kv {
                Some((k, v)) => {
                    let k = self.type_of_expr(k);
                    let v = self.type_of_expr(v);
                    Type::Map(Box::new(k), Box::new(v))
                }
                None => Type::any_map(),
            },
            TypeKind::Function {
                explicit,
                params,
                ret,
            } => {
                if !explicit {
                    return Type::any_function();
                }
                let params: Vec<Type> = params.iter().map(|p| self.type_of_expr(p)).collect();
                let ret = ret.as_ref().map_or(Type::Any, |r| self.type_of_expr(r));
                Type::Function(Box::new(FnType {
                    min: params.len(),
                    max: params.len(),
                    params,
                    ret,
                }))
            }
            TypeKind::Generic { name, .. } => self.named_type(name),
            TypeKind::Nullable(inner) => self.type_of_expr(inner).nullable(),
            TypeKind::Union(ms) => {
                let ms = ms.iter().map(|m| self.type_of_expr(m)).collect();
                Type::union(ms)
            }
        }
    }

    fn named_type(&self, n: &str) -> Type {
        match n {
            "any" => Type::Any,
            "void" => Type::Void,
            "boolean" | "Boolean" => Type::Bool,
            "integer" | "Integer" => Type::Int,
            "real" | "Real" => Type::Real,
            "string" | "String" => Type::Str,
            "big_integer" | "BigInteger" => Type::Big,
            "Null" => Type::Null,
            "Number" => Type::union(vec![Type::Int, Type::Real]),
            "Object" => Type::Object,
            "Class" => Type::ClassValue(None),
            "Array" => Type::any_array(),
            "Map" => Type::any_map(),
            "Set" => Type::Set(Box::new(Type::Any)),
            "Interval" => Type::Interval(Box::new(Type::Any)),
            "Function" => Type::any_function(),
            other => match self.out.class_names.get(other) {
                Some(&c) => match &self.out.classes[c].enum_info {
                    Some(info) => info.base(),
                    None => Type::Instance(c),
                },
                None => Type::Any,
            },
        }
    }

    fn set_type<T>(&mut self, node: &T, t: Type) -> Type {
        self.out.types.insert(NodeId::of(node), t.clone());
        t
    }

    // -----------------------------------------------------------------------------------------
    // Scopes and variables

    fn cur_func(&self) -> FuncId {
        self.fstack.last().map_or(0, |f| f.func)
    }

    fn begin_scope(&mut self) {
        self.scopes.push(Scope { vars: Vec::new() });
    }

    fn end_scope(&mut self) {
        let Some(scope) = self.scopes.pop() else {
            return;
        };
        if self.strict {
            for (name, v) in scope.vars {
                let info = &self.out.vars[v];
                if info.uses == 0 && !name.starts_with('_') && !self.unused_ok_vars.contains(&v) {
                    let span = self.name_span(NAME_VAR, v);
                    self.warn(ErrorCode::UnusedVariable, span, vec![name]);
                }
            }
        }
    }

    /// Whether a local of that name is visible for a redeclaration test (spec syntax §7.4
    /// rule 2): the scope chain, stopping after a named function's own scopes.
    fn local_exists(&self, name: &str) -> bool {
        for (fi, f) in self.fstack.iter().enumerate().rev() {
            let end = self
                .fstack
                .get(fi + 1)
                .map_or(self.scopes.len(), |n| n.scope_base);
            for s in self.scopes[f.scope_base..end].iter().rev() {
                if s.vars.iter().any(|(n, _)| n == name) {
                    return true;
                }
            }
            if f.kind == FuncKind::Named {
                return false;
            }
        }
        false
    }

    /// Declares a local. Checks name availability (spec syntax §7.6 rule 5).
    fn declare(
        &mut self,
        name: &Ident,
        kind: VarKind,
        declared: Option<Type>,
        check: bool,
        foreach: bool,
    ) -> VarId {
        if check {
            // Legacy spec §1.5.2: v1 locals may take the name of a global or a function;
            // names redefined by assignment (§1.5.4) are never taken.
            let program_name = match self.prog.get(&name.name) {
                Some(ProgName::Global(g)) => !self.out.redefined.iter().any(|r| r.0 == *g),
                Some(ProgName::Function(_)) => true,
                _ => false,
            } && self.version >= 2;
            let class_name = matches!(
                self.prog.get(&name.name),
                Some(ProgName::Class(_) | ProgName::Builtin(_))
            ) && !matches!(self.prog.get(&name.name), Some(ProgName::Builtin(_)))
                // Class names live in the main block, invisible from named functions.
                && !self.fstack.iter().any(|f| f.kind == FuncKind::Named);
            // Oracle (v5): a foreach variable may shadow a function but not a global.
            let global = matches!(self.prog.get(&name.name), Some(ProgName::Global(_)));
            let taken = if self.v5() {
                self.local_exists(&name.name) || class_name || (foreach && global)
            } else {
                program_name || class_name || self.local_exists(&name.name)
            };
            if taken {
                self.pre_err(
                    ErrorCode::VariableNameUnavailable,
                    name.span,
                    vec![name.name.clone()],
                );
            }
        }
        let func = self.cur_func();
        let slot = self.out.funcs[func].slots;
        self.out.funcs[func].slots += 1;
        let ty = declared.clone().unwrap_or(Type::Any);
        self.out.vars.push(VarInfo {
            name: name.name.clone(),
            func,
            slot,
            kind,
            captured: false,
            declared,
            ty,
            uses: 0,
        });
        let id = self.out.vars.len() - 1;
        self.name_spans.insert((NAME_VAR, id), name.span);
        if let Some(s) = self.scopes.last_mut() {
            s.vars.push((name.name.clone(), id));
        }
        id
    }

    /// The span of a declared name ([`Analyzer::name_spans`]).
    fn name_span(&self, kind: u8, id: usize) -> Span {
        self.name_spans
            .get(&(kind, id))
            .copied()
            .unwrap_or_default()
    }

    /// Records that the current function uses variable `v` (captures across functions).
    fn use_var(&mut self, v: VarId) {
        let owner = self.out.vars[v].func;
        let cur = self.cur_func();
        if owner == cur {
            return;
        }
        self.out.vars[v].captured = true;
        for f in self.fstack.iter().rev() {
            if f.func == owner {
                break;
            }
            let caps = &mut self.out.funcs[f.func].captures;
            if !caps.contains(&v) {
                caps.push(v);
            }
        }
    }

    /// Looks a name up (spec syntax §7.3). Does not report unknown names.
    /// The local `name` visible here (walking anonymous functions up to the first boundary).
    fn lookup_local(&self, name: &str) -> Option<VarId> {
        for fi in (0..self.fstack.len()).rev() {
            let f = &self.fstack[fi];
            let end = self
                .fstack
                .get(fi + 1)
                .map_or(self.scopes.len(), |n| n.scope_base);
            let found = self.scopes[f.scope_base..end]
                .iter()
                .rev()
                .find_map(|s| s.vars.iter().rev().find(|(n, _)| n == name).map(|x| x.1));
            if found.is_some() {
                return found;
            }
            if !matches!(f.kind, FuncKind::Lambda | FuncKind::Anonymous) {
                return None;
            }
        }
        None
    }

    /// v2–4 (oracle bcc97d9): inside instance methods and constructors, the field `u_<n>` is
    /// the in-scope local `<n>` (reads and writes); inside anonymous functions of those, the
    /// fields `ai`, `thiz` and `values` are the function's own hidden parameters.
    fn java_shadow(&self, field: &str) -> Option<JavaShadow> {
        if !(2..=4).contains(&self.version) {
            return None;
        }
        let ctx = self.class_ctx?;
        if ctx.is_static {
            return None;
        }
        if let Some(local) = field.strip_prefix("u_")
            && let Some(v) = self.lookup_local(local)
        {
            return Some(JavaShadow::Local(v));
        }
        let in_anonymous = self
            .fstack
            .last()
            .is_some_and(|f| matches!(f.kind, FuncKind::Lambda | FuncKind::Anonymous));
        match field {
            "ai" if in_anonymous => Some(JavaShadow::Ai),
            "thiz" if in_anonymous => Some(JavaShadow::Thiz),
            "values" if in_anonymous => Some(JavaShadow::Values),
            _ => None,
        }
    }

    /// A write through a v2–4 [`JavaShadow`] (oracle bcc97d9): only a plain `this.u_x = …`
    /// and unqualified `u_x` writes reach the local; the other writes of `this.u_x` /
    /// `this['u_x']` reach the field. A local of an enclosing function (or a hidden parameter)
    /// cannot be written from an anonymous function (`COMPILE_JAVA`); `++this.u_x` is
    /// refused (`CANT_ASSIGN_VALUE`).
    fn java_shadow_write(&mut self, e: &Expr, target: &Expr, plain: bool, prefix: bool) {
        let t = strip_parens(target);
        let id = NodeId::of(t);
        let Some(s) = self.out.java_shadow.get(&id).copied() else {
            return;
        };
        let member = matches!(t.kind, ExprKind::Member { .. });
        let index = matches!(t.kind, ExprKind::Index { .. });
        if member && prefix {
            self.err(ErrorCode::CantAssignValue, e.span, vec![]);
            return;
        }
        if index || (member && !plain) {
            self.out.java_shadow.remove(&id);
            return;
        }
        let outer = match s {
            JavaShadow::Local(v) => self.out.vars[v].func != self.cur_func(),
            _ => true,
        };
        if outer
            && self
                .fstack
                .last()
                .is_some_and(|f| f.kind == FuncKind::Anonymous)
        {
            self.err(ErrorCode::CompileJava, e.span, vec![]);
        }
    }

    /// Records a [`JavaShadow`] for `e`; returns the expression's type.
    fn record_java_shadow(&mut self, e: &Expr, s: JavaShadow) -> Type {
        self.out.java_shadow.insert(NodeId::of(e), s);
        match s {
            JavaShadow::Local(v) => {
                self.use_var(v);
                self.out.vars[v].uses += 1;
                self.out.vars[v].ty.clone()
            }
            _ => Type::Any,
        }
    }

    fn lookup(&mut self, name: &str) -> Binding {
        // Locals: walk functions down to the first boundary (named function / method).
        let mut boundary_reached = false;
        let mut in_main_chain = false;
        for fi in (0..self.fstack.len()).rev() {
            let f = self.fstack[fi].clone();
            let end = self
                .fstack
                .get(fi + 1)
                .map_or(self.scopes.len(), |n| n.scope_base);
            let found = self.scopes[f.scope_base..end]
                .iter()
                .rev()
                .find_map(|s| s.vars.iter().rev().find(|(n, _)| n == name).map(|x| x.1));
            if let Some(v) = found {
                return Binding::Local(v);
            }
            match f.kind {
                FuncKind::Main => {
                    in_main_chain = true;
                    break;
                }
                FuncKind::Lambda | FuncKind::Anonymous => {}
                _ => {
                    boundary_reached = true;
                    break;
                }
            }
        }
        let _ = (boundary_reached, in_main_chain);
        if self.v5()
            && let Some(b) = self.lookup_member(name)
        {
            return b;
        }
        if let Some(p) = self.prog.get(name).copied() {
            return match p {
                ProgName::Builtin(b) => Binding::BuiltinClass(b.to_string()),
                ProgName::Class(c) => Binding::Class(c),
                ProgName::Function(f) => Binding::Function(f),
                ProgName::Global(g) => Binding::Global(g),
            };
        }
        if !self.v5()
            && let Some(b) = self.lookup_member(name)
        {
            return b;
        }
        if CONSTANTS.contains(&name)
            || (self.v5() && V5_CONSTANTS.contains(&name))
            || self.host_constant(name).is_some()
        {
            return Binding::Constant(name.to_string());
        }
        if stdlib::FUNCTIONS.iter().any(|d| d.name == name) || self.host_has_function(name) {
            return Binding::System(name.to_string());
        }
        Binding::Unknown
    }

    fn lookup_member(&self, name: &str) -> Option<Binding> {
        let ctx = self.class_ctx?;
        let chain = self.out.class_chain(ctx.class);
        if !ctx.is_static {
            for &c in &chain {
                if self.out.classes[c].fields.iter().any(|f| f.name == name) {
                    return Some(Binding::Field(c, name.to_string()));
                }
            }
            for &c in &chain {
                if self.out.classes[c].methods.iter().any(|f| f.name == name) {
                    return Some(Binding::Method(c, name.to_string()));
                }
            }
        }
        for &c in &chain {
            if self.out.classes[c]
                .static_fields
                .iter()
                .any(|f| f.name == name)
            {
                return Some(Binding::StaticField(c, name.to_string()));
            }
        }
        for &c in &chain {
            if self.out.classes[c]
                .static_methods
                .iter()
                .any(|f| f.name == name)
            {
                return Some(Binding::StaticMethod(c, name.to_string()));
            }
        }
        None
    }

    fn field_info(
        &self,
        class: ClassId,
        name: &str,
        is_static: bool,
    ) -> Option<(ClassId, FieldInfo)> {
        for c in self.out.class_chain(class) {
            let list = if is_static {
                &self.out.classes[c].static_fields
            } else {
                &self.out.classes[c].fields
            };
            if let Some(f) = list.iter().find(|f| f.name == name) {
                return Some((c, f.clone()));
            }
        }
        None
    }

    fn method_info(
        &self,
        class: ClassId,
        name: &str,
        is_static: bool,
    ) -> Vec<(ClassId, MethodInfo)> {
        let mut out = Vec::new();
        for c in self.out.class_chain(class) {
            let list = if is_static {
                &self.out.classes[c].static_methods
            } else {
                &self.out.classes[c].methods
            };
            for m in list.iter().filter(|m| m.name == name) {
                out.push((c, m.clone()));
            }
        }
        out
    }

    /// The type of a method read as a value: its signature when it has one overload, else a
    /// function of unknown arity.
    fn method_value_type(&self, c: ClassId, name: &str, is_static: bool) -> Type {
        match self.method_info(c, name, is_static).as_slice() {
            [(_, m)] => Type::Function(Box::new(FnType {
                params: self.param_types(m.func),
                min: m.min,
                max: m.max,
                ret: self.out.funcs[m.func].ret.clone(),
            })),
            _ => Type::Function(Box::new(FnType {
                params: Vec::new(),
                min: 0,
                max: usize::MAX,
                ret: Type::Any,
            })),
        }
    }

    fn binding_type(&mut self, b: &Binding) -> Type {
        match b {
            Binding::Local(v) => self.out.vars[*v].ty.clone(),
            Binding::Global(g) => self.out.globals[*g].ty.clone(),
            Binding::Function(f) => {
                let info = &self.out.funcs[*f];
                Type::Function(Box::new(FnType {
                    params: vec![Type::Any; info.max_args],
                    min: info.min_args,
                    max: info.max_args,
                    ret: info.ret.clone(),
                }))
            }
            Binding::System(name) => {
                if let FunctionLookup::Found(f) = self.host_function(name) {
                    return host_fn_type(f);
                }
                let (min, max) = stdlib::FUNCTIONS
                    .iter()
                    .find(|d| d.name == name)
                    .map_or((0, 0), |d| (d.min_args, d.max_args));
                Type::Function(Box::new(FnType {
                    params: vec![Type::Any; max],
                    min,
                    max,
                    ret: Type::Any,
                }))
            }
            Binding::Class(c) => Type::ClassValue(Some(ClassRef::User(*c))),
            Binding::BuiltinClass(_) => Type::ClassValue(None),
            Binding::Constant(n) => match n.as_str() {
                "PI" | "E" | "Infinity" | "NaN" => Type::Real,
                n if !CONSTANTS.contains(&n) && !V5_CONSTANTS.contains(&n) => {
                    self.host_constant(n).unwrap_or(Type::Any)
                }
                _ => Type::Int,
            },
            Binding::Field(c, n) => self
                .field_info(*c, n, false)
                .and_then(|f| f.1.declared)
                .unwrap_or(Type::Any),
            Binding::StaticField(c, n) => self
                .field_info(*c, n, true)
                .and_then(|f| f.1.declared)
                .unwrap_or(Type::Any),
            // A method read by its bare name is typed by its signature (one overload), or as a
            // function of unknown arity.
            Binding::Method(c, n) => self.method_value_type(*c, n, false),
            Binding::StaticMethod(c, n) => self.method_value_type(*c, n, true),
            Binding::This => match self.class_ctx {
                Some(c) => match &self.out.classes[c.class].enum_info {
                    Some(info) => info.base(),
                    None => Type::Instance(c.class),
                },
                None => Type::Any,
            },
            Binding::ThisClass(c) => Type::ClassValue(Some(ClassRef::User(*c))),
            Binding::Super(c) => match self.out.classes[*c].parent {
                Some(p) => Type::ClassValue(Some(ClassRef::User(p))),
                None => Type::Any,
            },
            Binding::Unknown => Type::Any,
        }
    }

    // -----------------------------------------------------------------------------------------
    // Classes and functions

    fn analyze_class(&mut self, c: &ClassDecl) {
        let id = self.out.class_names[&c.name.name];
        // PRIVATE_CONSTRUCTOR: a user parent whose 0-ary constructor is private.
        if let Some(p) = self.out.classes[id].parent {
            let private = self.out.classes[p]
                .constructors
                .iter()
                .any(|k| k.min == 0 && k.access == Access::Private);
            if private {
                let pname = self.out.classes[p].name.clone();
                self.diag(
                    self.strict,
                    ErrorCode::PrivateConstructor,
                    c.name.span,
                    vec![pname],
                );
            }
        }
        // Overrides (spec syntax §9.3 rule 6, 7).
        for m in &self.out.classes[id].methods.clone() {
            let mut parent_method = None;
            if let Some(p) = self.out.classes[id].parent {
                for pc in self.out.class_chain(p) {
                    if let Some(pm) = self.out.classes[pc]
                        .methods
                        .iter()
                        .find(|x| x.name == m.name && x.min <= m.max && m.min <= x.max)
                    {
                        parent_method = Some(pm.clone());
                        break;
                    }
                }
            }
            let member = &c.members[m.member];
            let name_span = match &member.kind {
                MemberKind::Method { name, .. } => name.span,
                _ => member.span,
            };
            match parent_method {
                Some(pm) => {
                    let rank = |a: Access| match a {
                        Access::Public => 0,
                        Access::Protected => 1,
                        Access::Private => 2,
                    };
                    if rank(m.access) > rank(pm.access) {
                        let lvl = |a: Access| match a {
                            Access::Public => "public",
                            Access::Protected => "protected",
                            Access::Private => "private",
                        };
                        self.diag(
                            self.v5(),
                            ErrorCode::OverriddenMethodNarrowerVisibility,
                            name_span,
                            vec![m.name.clone(), lvl(m.access).into(), lvl(pm.access).into()],
                        );
                    }
                }
                None => {
                    if member.annotations.iter().any(|a| a.name.name == "override") {
                        self.err(
                            ErrorCode::AnnotationOverrideNoParent,
                            name_span,
                            vec![m.name.clone()],
                        );
                    }
                }
            }
        }
        for member in &c.members {
            for a in &member.annotations {
                if a.name.name == "todo" {
                    // Oracle: at the member's name, without parameters.
                    let span = match &member.kind {
                        MemberKind::Field { name, .. } | MemberKind::Method { name, .. } => {
                            name.span
                        }
                        MemberKind::Constructor { .. } => member.span,
                    };
                    self.warn(ErrorCode::AnnotationTodo, span, vec![]);
                }
            }
        }
        // Members in order.
        for (i, member) in c.members.iter().enumerate() {
            if c.is_enum() && !matches!(member.kind, MemberKind::Method { .. }) {
                // ENUM_RESTRICTED (reported with the constants): not registered.
                continue;
            }
            let is_static = member.static_span.is_some();
            match &member.kind {
                MemberKind::Field { ty, name, init } => {
                    let func = if is_static {
                        self.out.classes[id].static_init_func
                    } else {
                        self.out.classes[id].init_func
                    };
                    self.enter_class_func(id, func, is_static, false);
                    // An instance field's initialiser sees no class scope: `this` and the
                    // class's members, static ones included, are unknown there (Java
                    // generator, 2026-12-15: `integer w = d * 3`, `this.d`, `S`, `m()` are
                    // UNKNOWN_VARIABLE_OR_FUNCTION; `A.S` and globals work).
                    if !is_static {
                        self.class_ctx = None;
                    }
                    if let Some(init) = init {
                        let t = self.expr(init);
                        if let Some(ty) = ty {
                            let declared = self.type_of_expr(ty);
                            let cast = declared.accepts(&t, &self.out);
                            if cast > Cast::Upcast && cast != Cast::Equals {
                                let incompatible = cast == Cast::Incompatible;
                                let code = if incompatible {
                                    ErrorCode::AssignmentIncompatibleType
                                } else {
                                    ErrorCode::DangerousConversionVariable
                                };
                                let params = vec![
                                    self.text(init.span),
                                    self.ty(&t),
                                    name.name.clone(),
                                    self.ty(&declared),
                                ];
                                self.diag(self.strict && incompatible, code, init.span, params);
                            }
                        }
                    }
                    self.leave_class_func();
                }
                MemberKind::Method {
                    params,
                    body,
                    guard,
                    ..
                } => {
                    let func = self.out.func_nodes[&NodeId::of(member)];
                    self.enter_class_func(id, func, is_static, false);
                    self.params(params, true);
                    if let Some((p, _)) = guard {
                        let _ = p;
                    }
                    let ret = if self.out.funcs[func].ret_declared {
                        Some(self.out.funcs[func].ret.clone())
                    } else {
                        None
                    };
                    self.ret_stack.push(ret);
                    self.stmts(&body.statements);
                    self.ret_stack.pop();
                    if self.v5()
                        && member.annotations.iter().any(|a| a.name.name == "tailrec")
                        && let MemberKind::Method { name, .. } = &member.kind
                    {
                        let mname = name.name.clone();
                        self.check_tailrec(&body.statements, &|_| false, Some(&mname));
                    }
                    self.leave_class_func();
                }
                MemberKind::Constructor { params, body } => {
                    let func = self.out.func_nodes[&NodeId::of(member)];
                    self.enter_class_func(id, func, false, true);
                    self.params(params, true);
                    self.ret_stack.push(Some(Type::Void));
                    self.stmts(&body.statements);
                    self.ret_stack.pop();
                    self.leave_class_func();
                }
            }
            let _ = i;
        }
    }

    fn enter_class_func(&mut self, class: ClassId, func: FuncId, is_static: bool, ctor: bool) {
        self.class_ctx = Some(ClassCtx {
            class,
            is_static,
            in_constructor: ctor,
        });
        let kind = self.out.funcs[func].kind;
        self.fstack.push(FCtx {
            func,
            scope_base: self.scopes.len(),
            kind,
        });
        self.begin_scope();
    }

    fn leave_class_func(&mut self) {
        self.end_scope();
        self.fstack.pop();
        self.class_ctx = None;
    }

    fn params(&mut self, params: &[Param], method: bool) {
        let func = self.cur_func();
        let mut seen: Vec<String> = Vec::new();
        let mut had_default = false;
        let mut prev_span = None;
        for p in params {
            if seen.contains(&p.name.name) {
                if method {
                    self.pre_err(
                        ErrorCode::DuplicatedArgument,
                        p.name.span,
                        vec![p.name.name.clone()],
                    );
                } else {
                    self.pre_err(
                        ErrorCode::ParameterNameUnavailable,
                        p.name.span,
                        vec![p.name.name.clone()],
                    );
                }
            }
            if p.default.is_none() && had_default {
                if method {
                    let span = prev_span.unwrap_or(p.span);
                    self.pre_err(ErrorCode::DefaultArgumentNotEnd, span, vec![]);
                } else {
                    self.pre_err(ErrorCode::DefaultArgumentNotEnd, p.name.span, vec![]);
                }
            }
            if p.default.is_some() {
                had_default = true;
            }
            prev_span = Some(p.span);
            seen.push(p.name.name.clone());
            let declared = p.ty.as_ref().map(|t| self.type_of_expr(t));
            if let Some(d) = &p.default {
                let t = self.expr(d);
                if let Some(pt) = &declared
                    && !matches!(d.kind, ExprKind::Null)
                    && pt.accepts(&t, &self.out) == Cast::Incompatible
                {
                    let params = vec![
                        self.text(d.span),
                        self.ty(&t),
                        p.name.name.clone(),
                        self.ty(pt),
                    ];
                    self.warn(ErrorCode::AssignmentIncompatibleType, d.span, params);
                }
            }
            let v = self.declare(&p.name, VarKind::Param, declared, false, false);
            self.tag_var(v, p.ty.as_ref());
            self.out.decls.insert(NodeId::of(p), v);
            self.out.funcs[func].params.push(v);
        }
    }

    fn analyze_function(&mut self, f: &FunctionDecl) {
        let id = self.out.func_nodes[&NodeId::of(f)];
        for a in &f.annotations {
            if a.name.name == "todo" {
                self.warn(ErrorCode::AnnotationTodo, f.name.span, vec![]);
            }
        }
        self.fstack.push(FCtx {
            func: id,
            scope_base: self.scopes.len(),
            kind: FuncKind::Named,
        });
        self.begin_scope();
        self.params(&f.params, false);
        let ret = if self.out.funcs[id].ret_declared {
            Some(self.out.funcs[id].ret.clone())
        } else {
            None
        };
        self.ret_stack.push(ret);
        self.returned.push(Vec::new());
        self.stmts(&f.body.statements);
        let returned = self.returned.pop().unwrap_or_default();
        self.ret_stack.pop();
        self.end_scope();
        self.fstack.pop();
        if self.v5() && f.annotations.iter().any(|a| a.name.name == "tailrec") {
            self.check_tailrec(
                &f.body.statements,
                &|b| matches!(b, Some(Binding::Function(x)) if *x == id),
                None,
            );
        }
        // v5 infers the return type of an untyped function from its `return`s.
        if self.v5() && !self.out.funcs[id].ret_declared {
            let mut ts = returned;
            let ends_with_return = matches!(
                f.body.statements.last().map(|s| &s.kind),
                Some(StmtKind::Return(r)) if !r.optional
            );
            if !ends_with_return {
                ts.push(Type::Null);
            }
            self.out.funcs[id].ret = Type::union(ts);
        }
    }

    /// `@tailrec` (v5): every self-call must be the direct value of a `return`
    /// (`ANNOTATION_TAILREC_NOT_TAIL` at the first offending call).
    fn check_tailrec(
        &mut self,
        body: &[Stmt],
        is_self: &dyn Fn(Option<&Binding>) -> bool,
        method: Option<&str>,
    ) {
        let mut bad: Option<Span> = None;
        let bindings = &self.out.bindings;
        visit_stmts(body, &mut |e, tail| {
            if let ExprKind::Call { callee, .. } = &e.kind {
                let self_call = match &callee.kind {
                    ExprKind::Ident(n) => {
                        is_self(bindings.get(&NodeId::of(&**callee)))
                            || method.is_some_and(|m| m == n)
                    }
                    ExprKind::Member { object, name, .. } => {
                        matches!(object.kind, ExprKind::This)
                            && method.is_some_and(|m| m == name.name)
                    }
                    _ => false,
                };
                if self_call && !tail && bad.is_none() {
                    bad = Some(e.span);
                }
            }
        });
        if let Some(span) = bad {
            self.err(ErrorCode::AnnotationTailrecNotTail, span, vec![]);
        }
    }

    // -----------------------------------------------------------------------------------------
    // Statements

    fn stmts(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            self.stmt(s);
        }
    }

    fn body(&mut self, b: &Body) {
        self.begin_scope();
        self.narrowings.push(Vec::new());
        match b {
            Body::Block(block) => self.stmts(&block.statements),
            Body::Single(s) => self.stmt(s),
            Body::Empty(_) => {}
        }
        self.narrowings.pop();
        self.end_scope();
    }

    /// Flow mode: after a loop that only ends when its condition is false (no `break`), what
    /// the condition implies when false holds.
    fn after_loop(&mut self, body: &Body, when_false: Narrowings) {
        if !body_breaks(body)
            && let Some(frame) = self.narrowings.last_mut()
        {
            frame.extend(when_false);
        }
    }

    /// Analyses a condition and returns the narrowings it implies when true and when false.
    fn cond(&mut self, e: &Expr) -> (Narrowings, Narrowings) {
        self.expr(e);
        self.narrowings_of(e)
    }

    // -----------------------------------------------------------------------------------------
    // Flow narrowing (oracle: `x != null`, `x instanceof C`, `mapContainsKey(m, k)` /
    // `m.containsKey(k)` refine the type of `x`, `this.f`, `x.f` or `m[k]` where they hold)

    /// Whether `object` is a construction `C(args)` of a user class declaring field `name`.
    fn constructed_field(&self, object: &Expr, name: &str) -> bool {
        let ExprKind::Call { callee, .. } = &strip_parens(object).kind else {
            return false;
        };
        match self.out.bindings.get(&NodeId::of(&**callee)) {
            Some(Binding::Class(c)) => self.field_info(*c, name, false).is_some(),
            _ => false,
        }
    }

    /// v5 generics: the type of field `name` of `[new] C(args)` when it is declared with a type
    /// variable of `C` bound by the constructor's arguments.
    fn generic_field(&self, object: &Expr, name: &str) -> Option<Type> {
        // `new C(args).f` parses as `new (C(args).f)`: the object is the call `C(args)`.
        let inner = match &strip_parens(object).kind {
            ExprKind::Unary {
                op: UnaryOp::New,
                operand,
                ..
            } => strip_parens(operand),
            _ => strip_parens(object),
        };
        let ExprKind::Call { callee, args } = &inner.kind else {
            return None;
        };
        let Some(Binding::Class(c)) = self.out.bindings.get(&NodeId::of(&**callee)) else {
            return None;
        };
        let g = self.generic_classes.get(c)?;
        let var = g.fields.get(name)?;
        let n = args.len();
        let (_, _, vars) = g.ctors.iter().find(|(a, b, _)| *a <= n && n <= *b)?;
        let arg_ts: Vec<Type> = args
            .iter()
            .map(|a| {
                self.out
                    .types
                    .get(&NodeId::of(a))
                    .cloned()
                    .unwrap_or(Type::Any)
            })
            .collect();
        bind_type_var(var, vars, &arg_ts)
    }

    /// The narrowing key of an expression: a variable, a field of `this` or of a variable, or
    /// a map entry `m[k]` with `m` a variable and `k` a variable or a literal.
    fn narrow_key(&self, e: &Expr) -> Option<String> {
        match &e.kind {
            ExprKind::Paren(x) => self.narrow_key(x),
            ExprKind::Ident(n) => match self.out.bindings.get(&NodeId::of(e))? {
                Binding::Local(v) => Some(format!("v{v}")),
                Binding::Global(g) => Some(format!("g{g}")),
                Binding::Field(..) => Some(format!("this.{n}")),
                _ => None,
            },
            ExprKind::Member {
                object,
                name,
                optional: false,
            } => match &object.kind {
                ExprKind::This => Some(format!("this.{}", name.name)),
                ExprKind::Ident(_) => {
                    let base = self.narrow_key(object)?;
                    (!base.starts_with("this.")).then(|| format!("{base}.{}", name.name))
                }
                _ => None,
            },
            ExprKind::Index {
                target,
                index,
                optional: false,
            } => self.entry_key(target, index),
            _ => None,
        }
    }

    /// The narrowing key of the map entry `target[index]`.
    fn entry_key(&self, target: &Expr, index: &Expr) -> Option<String> {
        let base = self.narrow_key(target)?;
        if base.contains('.') {
            return None;
        }
        let key = match &index.kind {
            ExprKind::Number(n) => format!("n:{}", n.raw),
            ExprKind::String(s) => format!("s:{}", s.value),
            ExprKind::Ident(_) => self.narrow_key(index).filter(|k| !k.contains('.'))?,
            _ => return None,
        };
        Some(format!("{base}[{key}]"))
    }

    /// The narrowed type of an expression, if a narrowing applies to it.
    fn narrowed(&self, e: &Expr) -> Option<Type> {
        if self.narrowings.iter().all(Vec::is_empty) {
            return None;
        }
        let key = self.narrow_key(e)?;
        self.narrowings
            .iter()
            .rev()
            .flat_map(|f| f.iter().rev())
            .find(|(k, _)| *k == key)
            .map(|(_, t)| t.clone())
    }

    /// Forgets the narrowings of an assigned expression (and of what depends on it).
    fn forget_narrowing(&mut self, e: &Expr) {
        let Some(key) = self.narrow_key(e) else {
            return;
        };
        self.forget_key(&key);
    }

    /// Forgets the narrowings of a key and of what depends on it (a key ending with `[`: of
    /// all the entries of a map).
    fn forget_key(&mut self, key: &str) {
        if self.flow {
            self.forgotten.push(key.to_string());
        }
        for frame in &mut self.narrowings {
            frame.retain(|(k, _)| !covers(key, k));
        }
    }

    /// Runs `f` with narrowings in force.
    fn narrowed_by<T>(&mut self, n: Narrowings, f: impl FnOnce(&mut Self) -> T) -> T {
        self.narrowings.push(n);
        let r = f(self);
        self.narrowings.pop();
        r
    }

    /// Narrowings implied by an analysed condition: `(when true, when false)`.
    fn narrowings_of(&self, e: &Expr) -> (Narrowings, Narrowings) {
        use BinaryOp::*;
        let ty = |x: &Expr| {
            self.out
                .types
                .get(&NodeId::of(x))
                .cloned()
                .unwrap_or(Type::Any)
        };
        match &e.kind {
            ExprKind::Paren(x) => self.narrowings_of(x),
            ExprKind::Unary {
                op: UnaryOp::Not | UnaryOp::NotKeyword,
                operand,
                ..
            } => {
                let (t, f) = self.narrowings_of(operand);
                (f, t)
            }
            ExprKind::Binary {
                op, left, right, ..
            } => match op {
                And => {
                    let (mut t, _) = self.narrowings_of(left);
                    t.extend(self.narrowings_of(right).0);
                    (t, Vec::new())
                }
                Or => {
                    let (lt, mut f) = self.narrowings_of(left);
                    let (rt, rf) = self.narrowings_of(right);
                    f.extend(rf);
                    // Flow mode: what both sides imply holds when either is true.
                    let t = if self.flow {
                        self.common(&lt, &rt)
                    } else {
                        Vec::new()
                    };
                    (t, f)
                }
                Ne | StrictNe | IsNot | Eq | StrictEq | Is => {
                    if self.flow
                        && let Some((k, yes, no)) = self.type_test(left, right)
                    {
                        let (yes, no) = (
                            yes.map(|t| vec![(k.clone(), t)]).unwrap_or_default(),
                            no.map(|t| vec![(k, t)]).unwrap_or_default(),
                        );
                        return if matches!(op, Ne | StrictNe | IsNot) {
                            (no, yes)
                        } else {
                            (yes, no)
                        };
                    }
                    let x = match (&left.kind, &right.kind) {
                        (_, ExprKind::Null) => left,
                        (ExprKind::Null, _) => right,
                        _ => return (Vec::new(), Vec::new()),
                    };
                    let Some(k) = self.narrow_key(x) else {
                        return (Vec::new(), Vec::new());
                    };
                    let t = ty(x);
                    if !t.can_be_null() || t.is_any() {
                        return (Vec::new(), Vec::new());
                    }
                    let n = vec![(k, t.without_null())];
                    if matches!(op, Ne | StrictNe | IsNot) {
                        (n, Vec::new())
                    } else {
                        (Vec::new(), n)
                    }
                }
                Instanceof => match (
                    self.narrow_key(left),
                    self.out.bindings.get(&NodeId::of(&**right)),
                ) {
                    (Some(k), Some(Binding::Class(c))) => {
                        // Flow mode: when false, not an instance of the class or a subclass.
                        let no = if self.flow {
                            let t = ty(left);
                            let rest: Vec<Type> = t
                                .members()
                                .into_iter()
                                .filter(|m| {
                                    !matches!(m, Type::Instance(x)
                                        if self.out.class_chain(*x).contains(c))
                                })
                                .collect();
                            if t.is_any() || rest.len() == t.members().len() || rest.is_empty() {
                                Vec::new()
                            } else {
                                vec![(k.clone(), Type::union(rest))]
                            }
                        } else {
                            Vec::new()
                        };
                        (vec![(k, Type::Instance(*c))], no)
                    }
                    _ => (Vec::new(), Vec::new()),
                },
                _ => (Vec::new(), Vec::new()),
            },
            ExprKind::Call { callee, args }
                if self.flow
                    && let Some(Binding::Function(fid)) =
                        self.out.bindings.get(&NodeId::of(&**callee))
                    && let Some((i, g)) = self.guards.get(fid)
                    && let Some(a) = args.get(*i)
                    && let Some(k) = self.narrow_key(a) =>
            {
                // Flow mode: a v5 type guard `-> p is T`.
                let t = ty(a);
                let rest = subtract(&t, g, &self.out);
                (
                    vec![(k.clone(), g.clone())],
                    rest.map(|r| vec![(k, r)]).unwrap_or_default(),
                )
            }
            ExprKind::Call { callee, args } => {
                let (map, key) = match (&callee.kind, args.as_slice()) {
                    (ExprKind::Ident(n), [m, k])
                        if n == "mapContainsKey"
                            && matches!(
                                self.out.bindings.get(&NodeId::of(&**callee)),
                                Some(Binding::System(_)) | None
                            ) =>
                    {
                        (m, k)
                    }
                    (ExprKind::Member { object, name, .. }, [k]) if name.name == "containsKey" => {
                        (&**object, k)
                    }
                    _ => return (Vec::new(), Vec::new()),
                };
                let Type::Map(_, v) = ty(map) else {
                    return (Vec::new(), Vec::new());
                };
                // Oracle: the entry is the same wherever it is read (map and key variables
                // never reassigned, the map never losing entries, the key immutable), and it
                // takes the value type only if the map never holds null.
                let (ExprKind::Ident(mname), false) = (&strip_parens(map).kind, v.is_any()) else {
                    return (Vec::new(), Vec::new());
                };
                let facts = &self.entry_facts;
                let key_ok = match &strip_parens(key).kind {
                    ExprKind::Number(n) => !n.raw.contains(['.', 'e', 'E']),
                    ExprKind::String(_) => true,
                    ExprKind::Ident(kn) => {
                        facts.stable(kn)
                            && matches!(
                                ty(key).without_null(),
                                Type::Int | Type::Real | Type::Bool | Type::Str | Type::Big
                            )
                    }
                    _ => false,
                };
                if !key_ok || !facts.stable_map(mname) || !facts.null_free(mname) {
                    return (Vec::new(), Vec::new());
                }
                match self.entry_key(map, key) {
                    Some(k) if *v != Type::Empty => (vec![(k, *v)], Vec::new()),
                    _ => (Vec::new(), Vec::new()),
                }
            }
            // Flow mode: a truthy value is not null.
            _ if self.flow => match self.narrow_key(e) {
                Some(k) => {
                    let t = ty(e);
                    if t.can_be_null() && !t.is_any() && t != Type::Null {
                        (vec![(k, t.without_null())], Vec::new())
                    } else {
                        (Vec::new(), Vec::new())
                    }
                }
                None => (Vec::new(), Vec::new()),
            },
            _ => (Vec::new(), Vec::new()),
        }
    }

    /// Flow mode: the union of two types, an instance of a class dropped when one of its
    /// superclasses is there.
    fn join_types(&self, a: Type, b: Type) -> Type {
        let ms = Type::union(vec![a, b]).members();
        let kept: Vec<Type> = ms
            .iter()
            .filter(|m| match m {
                Type::Instance(c) => !self.out.class_chain(*c)[1..]
                    .iter()
                    .any(|p| ms.contains(&Type::Instance(*p))),
                _ => true,
            })
            .cloned()
            .collect();
        Type::union(kept)
    }

    /// Flow mode: the narrowings two sets have in common (types joined).
    fn common(&self, a: &Narrowings, b: &Narrowings) -> Narrowings {
        a.iter()
            .filter_map(|(k, t)| {
                b.iter()
                    .rev()
                    .find(|(x, _)| x == k)
                    .map(|(_, u)| (k.clone(), self.join_types(t.clone(), u.clone())))
            })
            .collect()
    }

    /// Flow mode: `typeOf(x) == TYPE_…` (either order): the key of `x`, its type when the
    /// test holds, and when it does not (`None`: unchanged).
    fn type_test(&self, left: &Expr, right: &Expr) -> Option<(String, Option<Type>, Option<Type>)> {
        fn call_and_tag<'e>(a: &'e Expr, b: &'e Expr) -> Option<(&'e Expr, &'e Expr, &'e Expr)> {
            let ExprKind::Call { callee, args } = &strip_parens(a).kind else {
                return None;
            };
            match (&callee.kind, args.as_slice()) {
                (ExprKind::Ident(n), [x]) if n == "typeOf" => Some((callee, x, strip_parens(b))),
                _ => None,
            }
        }
        let (callee, x, tag_e) = call_and_tag(left, right).or_else(|| call_and_tag(right, left))?;
        if !matches!(
            self.out.bindings.get(&NodeId::of(callee)),
            Some(Binding::System(_)) | None
        ) || !matches!(
            self.out.bindings.get(&NodeId::of(tag_e)),
            Some(Binding::Constant(_))
        ) {
            return None;
        }
        let ExprKind::Ident(tag) = &tag_e.kind else {
            return None;
        };
        let k = self.narrow_key(x)?;
        let t = self
            .out
            .types
            .get(&NodeId::of(x))
            .cloned()
            .unwrap_or(Type::Any);
        let is = |m: &Type| -> bool {
            match tag.as_str() {
                "TYPE_NULL" => *m == Type::Null,
                "TYPE_NUMBER" => m.is_number(),
                "TYPE_BOOLEAN" => *m == Type::Bool,
                "TYPE_STRING" => *m == Type::Str,
                "TYPE_ARRAY" => matches!(m, Type::Array(_)),
                "TYPE_MAP" => matches!(m, Type::Map(..)),
                "TYPE_SET" => matches!(m, Type::Set(_)),
                "TYPE_INTERVAL" => matches!(m, Type::Interval(_)),
                "TYPE_FUNCTION" => matches!(m, Type::Function(_)),
                "TYPE_CLASS" => matches!(m, Type::ClassValue(_)),
                "TYPE_OBJECT" => matches!(m, Type::Object | Type::Instance(_)),
                _ => false,
            }
        };
        if t.is_any() {
            let yes = match tag.as_str() {
                "TYPE_NULL" => Type::Null,
                "TYPE_NUMBER" => Type::union(vec![Type::Int, Type::Real]),
                "TYPE_BOOLEAN" => Type::Bool,
                "TYPE_STRING" => Type::Str,
                "TYPE_ARRAY" => Type::Array(Box::new(Type::Any)),
                "TYPE_MAP" => Type::Map(Box::new(Type::Any), Box::new(Type::Any)),
                "TYPE_SET" => Type::Set(Box::new(Type::Any)),
                "TYPE_INTERVAL" => Type::Interval(Box::new(Type::Any)),
                "TYPE_CLASS" => Type::ClassValue(None),
                _ => return None,
            };
            return Some((k, Some(yes), None));
        }
        let (yes, no): (Vec<Type>, Vec<Type>) = t.members().into_iter().partition(|m| is(m));
        let yes = (!yes.is_empty() && !no.is_empty()).then(|| Type::union(yes));
        let no = (!no.is_empty() && yes.is_some()).then(|| Type::union(no));
        Some((k, yes, no))
    }

    /// Flow mode: the type of a variable after `= value`: the members of its declared type
    /// the value's type fits (exactly, else by widening).
    fn assigned_type(&self, decl: &Type, value: &Type) -> Option<Type> {
        if decl.is_any() || value.is_any() {
            return None;
        }
        let dm = decl.members();
        let mut out = Vec::new();
        for r in value.members() {
            let exact: Vec<&Type> = dm
                .iter()
                .filter(|m| m.accepts(&r, &self.out) == Cast::Equals)
                .collect();
            let pick = if exact.is_empty() {
                dm.iter()
                    .filter(|m| m.accepts(&r, &self.out) == Cast::Upcast)
                    .collect()
            } else {
                exact
            };
            if pick.is_empty() {
                return None;
            }
            out.extend(pick.into_iter().cloned());
        }
        let t = Type::union(out);
        (t != *decl).then_some(t)
    }

    /// Flow mode: the narrowing keys an assignment target may stand for, resolved by name
    /// (before the code is analysed: loop bodies).
    fn name_keys(&self, e: &Expr) -> Vec<String> {
        match &strip_parens(strip_non_null(e)).kind {
            ExprKind::Ident(n) => {
                let mut v: Vec<String> = self
                    .scopes
                    .iter()
                    .flat_map(|s| s.vars.iter())
                    .filter(|(x, _)| x == n)
                    .map(|(_, id)| format!("v{id}"))
                    .collect();
                if let Some(ProgName::Global(g)) = self.prog.get(n) {
                    v.push(format!("g{g}"));
                }
                v.push(format!("this.{n}"));
                v
            }
            ExprKind::Member { object, name, .. } => match &object.kind {
                ExprKind::This => vec![format!("this.{}", name.name)],
                ExprKind::Ident(_) => self
                    .name_keys(object)
                    .into_iter()
                    .filter(|k| !k.starts_with("this."))
                    .map(|k| format!("{k}.{}", name.name))
                    .collect(),
                _ => Vec::new(),
            },
            ExprKind::Index { target, .. } => self
                .name_keys(target)
                .into_iter()
                .filter(|k| !k.contains('.'))
                .map(|k| format!("{k}["))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Flow mode: forgets, before a loop, the narrowings of what its condition, body or
    /// update assigns (they do not hold on the next iterations).
    fn forget_assigned<'a>(&mut self, exprs: &[&'a Expr], bodies: &[&'a Body]) {
        let mut targets: Vec<&'a Expr> = Vec::new();
        let mut take = |e: &'a Expr, _: bool| {
            if let ExprKind::Binary { op, left, .. } = &e.kind
                && op.is_assignment()
            {
                targets.push(left);
            }
        };
        for e in exprs {
            visit_expr(e, false, &mut take);
        }
        for b in bodies {
            visit_body(b, &mut take);
        }
        let keys: Vec<String> = targets.iter().flat_map(|t| self.name_keys(t)).collect();
        for k in keys {
            self.forget_key(&k);
        }
    }

    /// Flow mode: analyses a body; its narrowings at the end (`None`: it does not reach its
    /// end).
    fn body_state(&mut self, b: &Body) -> Option<Narrowings> {
        self.begin_scope();
        self.narrowings.push(Vec::new());
        match b {
            Body::Block(block) => self.stmts(&block.statements),
            Body::Single(s) => self.stmt(s),
            Body::Empty(_) => {}
        }
        let frame = self.narrowings.pop().unwrap_or_default();
        self.end_scope();
        (!body_exits(b)).then_some(frame)
    }

    /// Flow mode: runs a branch with narrowings in force; its narrowings at the end.
    fn branch(
        &mut self,
        n: Narrowings,
        g: impl FnOnce(&mut Self) -> Option<Narrowings>,
    ) -> Option<Narrowings> {
        self.narrowings.push(n);
        let st = g(self);
        let mut frame = self.narrowings.pop().unwrap_or_default();
        st.map(|st| {
            frame.extend(st);
            frame
        })
    }

    /// Flow mode: an `if`, its branches joined: the narrowings that hold after it (`None`: no
    /// branch reaches its end).
    fn if_flow(&mut self, i: &IfStmt) -> Option<Narrowings> {
        let (t, f) = self.cond(&i.cond);
        let saved = self.narrowings.clone();
        let mark = self.forgotten.len();
        let a = self.branch(t, |s| s.body_state(&i.then_body));
        let fa = self.forgotten[mark..].to_vec();
        self.narrowings = saved.clone();
        let mark = self.forgotten.len();
        let b = match &i.else_branch {
            Some(e) => self.branch(f, |s| match &e.kind {
                ElseKind::If(inner) => s.if_flow(inner),
                ElseKind::Else(body) => s.body_state(body),
            }),
            None => Some(f),
        };
        let fb = self.forgotten[mark..].to_vec();
        self.narrowings = saved.clone();
        // What a branch reaching the end assigned no longer holds as before.
        let mut gone: Vec<String> = Vec::new();
        if a.is_some() {
            gone.extend(fa.iter().cloned());
        }
        if b.is_some() {
            gone.extend(fb.iter().cloned());
        }
        for k in &gone {
            for frame in &mut self.narrowings {
                frame.retain(|(x, _)| !covers(k, x));
            }
        }
        let (a, b) = match (a, b) {
            (None, None) => return None,
            (Some(x), None) | (None, Some(x)) => return Some(x),
            (Some(a), Some(b)) => (a, b),
        };
        let last =
            |n: &Narrowings, k: &str| n.iter().rev().find(|(x, _)| x == k).map(|(_, t)| t.clone());
        let before = |k: &str, log: &[String]| {
            if log.iter().any(|f| covers(f, k)) {
                return None;
            }
            saved
                .iter()
                .rev()
                .flat_map(|f| f.iter().rev())
                .find(|(x, _)| x == k)
                .map(|(_, t)| t.clone())
        };
        let mut out: Narrowings = Vec::new();
        for (k, _) in a.iter().chain(&b) {
            if out.iter().any(|(x, _)| x == k) {
                continue;
            }
            let ta = last(&a, k).or_else(|| before(k, &fa));
            let tb = last(&b, k).or_else(|| before(k, &fb));
            if let (Some(x), Some(y)) = (ta, tb) {
                out.push((k.clone(), self.join_types(x, y)));
            }
        }
        Some(out)
    }

    fn stmt(&mut self, s: &Stmt) {
        match &s.kind {
            StmtKind::Empty
            | StmtKind::Break
            | StmtKind::Continue
            | StmtKind::Include(_)
            | StmtKind::Import(_)
            | StmtKind::Package(_)
            | StmtKind::Depends(_) => {}
            StmtKind::Expr(e) => {
                self.expr(e);
                // @nodiscard / @pure on a discarded call.
                if let ExprKind::Call { callee, .. } = &e.kind
                    && let Some(Binding::Function(f)) =
                        self.out.bindings.get(&NodeId::of(&**callee))
                {
                    let info = &self.out.funcs[*f];
                    if info
                        .annotations
                        .iter()
                        .any(|a| a == "nodiscard" || a == "pure")
                    {
                        let name = info.name.clone();
                        self.warn(ErrorCode::AnnotationNodiscard, e.span, vec![name]);
                    }
                }
            }
            StmtKind::Var(v) => self.var_decl(v),
            StmtKind::Global(g) => self.global_decl(g),
            StmtKind::Return(r) => self.return_stmt(r, s.span),
            StmtKind::If(i) if self.flow => {
                if let Some(st) = self.if_flow(i)
                    && let Some(frame) = self.narrowings.last_mut()
                {
                    frame.extend(st);
                }
            }
            StmtKind::If(i) => self.if_stmt(i),
            StmtKind::While(w) if self.flow => {
                self.forget_assigned(&[&w.cond], &[&w.body]);
                let (t, f) = self.cond(&w.cond);
                self.narrowed_by(t, |a| a.body(&w.body));
                self.after_loop(&w.body, f);
            }
            StmtKind::While(w) => {
                self.cond(&w.cond);
                self.body(&w.body);
            }
            StmtKind::DoWhile(d) if self.flow => {
                self.forget_assigned(&[&d.cond], &[&d.body]);
                self.body(&d.body);
                let (_, f) = self.cond(&d.cond);
                self.after_loop(&d.body, f);
            }
            StmtKind::DoWhile(d) => {
                self.body(&d.body);
                self.cond(&d.cond);
            }
            StmtKind::For(f) => {
                let init = self.expr(&f.init);
                self.begin_scope();
                self.for_binding(&f.binding, None);
                // Strict mode: an untyped `var` loop variable has its initial value's type,
                // as any other variable.
                if self.strict
                    && matches!(f.binding.decl, ForDecl::Var(_))
                    && !init.is_any()
                    && let Some(&v) = self.out.decls.get(&NodeId::of(&f.binding))
                {
                    self.out.vars[v].ty = init;
                }
                if self.flow {
                    self.forget_assigned(&[&f.cond, &f.incr], &[&f.body]);
                    let (t, n) = self.cond(&f.cond);
                    self.narrowed_by(t, |a| {
                        a.expr(&f.incr);
                        a.body(&f.body);
                    });
                    self.after_loop(&f.body, n);
                } else {
                    self.cond(&f.cond);
                    self.expr(&f.incr);
                    self.body(&f.body);
                }
                self.end_scope();
            }
            StmtKind::ForIn(f) => {
                let t = self.expr(&f.iterable);
                self.foreach_checks(f, &t);
                self.begin_scope();
                let (kt, vt) = element_types(&t);
                if let Some(k) = &f.key {
                    self.for_binding(k, Some(kt));
                }
                self.for_binding(&f.value, Some(vt));
                if self.flow {
                    self.forget_assigned(&[], &[&f.body]);
                }
                self.body(&f.body);
                self.end_scope();
            }
            StmtKind::ForIt(f) => {
                let t = self.expr(&f.iterable);
                self.begin_scope();
                let it = Ident {
                    name: "it".into(),
                    span: f.for_span,
                };
                let (_, vt) = element_types(&t);
                let v = self.declare(&it, VarKind::Loop, None, true, true);
                self.out.vars[v].ty = vt;
                self.out.vars[v].uses += 1;
                self.out.it_vars.insert(NodeId::of(f), v);
                if self.flow {
                    self.forget_assigned(&[], &[&f.body]);
                }
                self.body(&f.body);
                self.end_scope();
            }
            StmtKind::Switch(sw) => {
                self.expr(&sw.subject);
                for clause in &sw.clauses {
                    for l in &clause.labels {
                        if let SwitchLabel::Case(e) = l {
                            self.expr(e);
                        }
                    }
                }
                let default = sw
                    .clauses
                    .iter()
                    .flat_map(|c| &c.labels)
                    .any(|l| matches!(l, SwitchLabel::Default(_)));
                if self.v5() && !default {
                    let cases: Vec<&Expr> = sw
                        .clauses
                        .iter()
                        .flat_map(|c| &c.labels)
                        .filter_map(|l| match l {
                            SwitchLabel::Case(e) => Some(e),
                            SwitchLabel::Default(_) => None,
                        })
                        .collect();
                    self.check_exhaustive(&sw.subject, &cases, s.span);
                }
                for clause in &sw.clauses {
                    self.begin_scope();
                    self.stmts(&clause.body);
                    self.end_scope();
                }
            }
            StmtKind::Block(b) => {
                self.begin_scope();
                self.stmts(&b.statements);
                self.end_scope();
            }
            StmtKind::Function(f) => {
                // Top-level functions are analysed before the main body; nested ones (an
                // error already reported by the parser) are analysed in place.
                if !self.out.func_nodes.contains_key(&NodeId::of(&**f)) {
                    let id = self.new_func(FuncKind::Named, f.name.name.clone(), None);
                    self.out.func_nodes.insert(NodeId::of(&**f), id);
                    let (min, max) = arity(&f.params);
                    self.out.funcs[id].min_args = min;
                    self.out.funcs[id].max_args = max;
                    let saved_class = self.class_ctx.take();
                    self.analyze_function(f);
                    self.class_ctx = saved_class;
                }
            }
            StmtKind::Class(_) => {}
            StmtKind::Export(e) => match e {
                ExportDecl::Decl(inner) => {
                    if let StmtKind::Var(v) = &inner.kind
                        && v.items
                            .iter()
                            .all(|i| self.out.global_decls.contains_key(&NodeId::of(i)))
                    {
                        for item in &v.items {
                            if let Some(init) = &item.init {
                                self.expr(init);
                            }
                        }
                    } else {
                        self.stmt(inner);
                    }
                }
                ExportDecl::From { .. } => {}
            },
        }
    }

    fn foreach_checks(&mut self, f: &ForInStmt, t: &Type) {
        let it = t.iterable();
        let text = self.text(f.iterable.span);
        if f.key.is_none() {
            if self.strict && it != Some(true) && !t.is_any() {
                self.warn(
                    ErrorCode::MayNotBeIterable,
                    f.iterable.span,
                    vec![text, self.ty(t)],
                );
            } else if it == Some(false) {
                self.warn(ErrorCode::NotIterable, f.iterable.span, vec![self.ty(t)]);
            }
        } else {
            if it == Some(false) {
                self.diag(
                    self.strict,
                    ErrorCode::NotIterable,
                    f.iterable.span,
                    vec![self.ty(t)],
                );
            }
            if self.strict && it != Some(true) && !t.is_any() {
                self.warn(
                    ErrorCode::MayNotBeIterable,
                    f.iterable.span,
                    vec![text, self.ty(t)],
                );
            }
        }
    }

    fn for_binding(&mut self, b: &ForBinding, elem: Option<Type>) {
        if let Some(r) = b.reference {
            let _ = r;
        }
        match &b.decl {
            ForDecl::None => {
                let binding = self.lookup(&b.name.name);
                match &binding {
                    Binding::Local(v) => {
                        let v = *v;
                        self.use_var(v);
                    }
                    Binding::Global(_) => {}
                    Binding::Field(..) | Binding::StaticField(..) => {
                        self.pre_err(
                            ErrorCode::VariableNameExpected,
                            b.name.span,
                            vec![b.name.name.clone()],
                        );
                    }
                    _ => {
                        self.pre_err(
                            ErrorCode::UnknownVariableOrFunction,
                            b.name.span,
                            vec![b.name.name.clone()],
                        );
                    }
                }
                self.out.bindings.insert(NodeId::of(b), binding);
            }
            ForDecl::Var(_) | ForDecl::Typed(_) => {
                let declared = match &b.decl {
                    ForDecl::Typed(t) => Some(self.type_of_expr(t)),
                    _ => None,
                };
                if let (Some(d), Some(e)) = (&declared, &elem)
                    && d.accepts(e, &self.out) == Cast::Incompatible
                {
                    let params = vec![self.ty(e), self.ty(d)];
                    self.warn(ErrorCode::IncompatibleType, b.name.span, params);
                }
                let foreach = elem.is_some();
                let v = self.declare(&b.name, VarKind::Loop, declared.clone(), true, foreach);
                if let ForDecl::Typed(t) = &b.decl {
                    self.tag_var(v, Some(t));
                }
                if declared.is_none()
                    && self.strict
                    && let Some(e) = elem
                {
                    self.out.vars[v].ty = e;
                }
                // Loop variables count as used (their declaration is a use).
                self.out.vars[v].uses += 1;
                self.out.decls.insert(NodeId::of(b), v);
            }
        }
    }

    fn var_decl(&mut self, v: &VarDecl) {
        let declared = match &v.kind {
            DeclKind::Typed(t) => Some(self.type_of_expr(t)),
            DeclKind::Var(_) => None,
        };
        let deprecated = v.annotations.iter().any(|a| a.name.name == "deprecated");
        let unused = v.annotations.iter().any(|a| a.name.name == "unused");
        for item in &v.items {
            for a in &v.annotations {
                if a.name.name == "todo" {
                    self.warn(ErrorCode::AnnotationTodo, item.name.span, vec![]);
                }
            }
            // A lambda initialiser can refer to the variable itself (spec semantics §6.6.3).
            let is_fn = item
                .init
                .as_ref()
                .is_some_and(|e| matches!(e.kind, ExprKind::Lambda(_) | ExprKind::Function(_)));
            let mut var = None;
            if is_fn {
                var = Some(self.declare(&item.name, VarKind::Local, declared.clone(), true, false));
            }
            let init_t = item.init.as_ref().map(|e| self.expr(e));
            let id = match var {
                Some(id) => id,
                None => self.declare(&item.name, VarKind::Local, declared.clone(), true, false),
            };
            if deprecated {
                self.deprecated_vars.push(id);
            }
            if unused {
                self.unused_ok_vars.push(id);
            }
            self.out.decls.insert(NodeId::of(item), id);
            match &v.kind {
                DeclKind::Typed(t) => self.tag_var(id, Some(t)),
                DeclKind::Var(_) => {
                    if let Some(init) = &item.init
                        && !self.enums.reassigned.contains(&item.name.name)
                        && let Some(c) = self.enum_of(init)
                    {
                        self.enums.vars.insert(id, c);
                    }
                }
            }
            if let (Some(init), Some(t)) = (&item.init, &init_t) {
                if let DeclKind::Typed(ty) = &v.kind {
                    let target = self.enum_of_type(Some(ty));
                    self.check_enum_store(target, declared.as_ref(), init, t);
                }
                if let Some(d) = &declared {
                    self.check_decl_cast(d, t, init, &item.name.name);
                } else if self.strict {
                    self.out.vars[id].ty = t.clone();
                }
            }
        }
    }

    fn check_decl_cast(&mut self, d: &Type, t: &Type, init: &Expr, name: &str) {
        let cast = d.accepts(t, &self.out);
        if cast == Cast::Incompatible {
            let params = vec![
                self.text(init.span),
                self.ty(t),
                name.to_string(),
                self.ty(d),
            ];
            self.err(ErrorCode::AssignmentIncompatibleType, init.span, params);
        } else if self.strict && (cast == Cast::SafeDowncast || cast == Cast::UnsafeDowncast) {
            let params = vec![
                self.text(init.span),
                self.ty(t),
                name.to_string(),
                self.ty(d),
            ];
            self.warn(ErrorCode::DangerousConversionVariable, init.span, params);
        }
    }

    fn global_decl(&mut self, g: &GlobalDecl) {
        for item in &g.items {
            for a in &g.annotations {
                if a.name.name == "todo" {
                    self.warn(ErrorCode::AnnotationTodo, item.name.span, vec![]);
                }
            }
            let id = self.out.global_decls.get(&NodeId::of(item)).copied();
            if let Some(init) = &item.init {
                let t = self.expr(init);
                if let Some(id) = id {
                    if let Some(d) = self.out.globals[id].declared.clone() {
                        let target = self.enums.globals.get(&id).copied();
                        self.check_enum_store(target, Some(&d), init, &t);
                        self.check_decl_cast(&d, &t, init, "global");
                    } else if self.strict {
                        self.out.globals[id].ty = t;
                    }
                }
            }
        }
    }

    fn return_stmt(&mut self, r: &ReturnStmt, span: Span) {
        // Oracle: return diagnostics end with the value (a `;` is not part of the statement).
        let span = match &r.value {
            Some(e) => Span {
                start: span.start,
                end: e.span.end,
            },
            None => span,
        };
        let t = match &r.value {
            Some(e) => self.expr(e),
            None => Type::Void,
        };
        if let Some(top) = self.returned.last_mut() {
            top.push(if t == Type::Void {
                Type::Null
            } else {
                t.clone()
            });
        }
        let expected = self.ret_stack.last().cloned().flatten();
        let Some(expected) = expected else {
            return;
        };
        // Oracle: `return? e` keeps null in the checked type (`=> big_integer { return? x }`
        // with `x: integer?` warns DANGEROUS_CONVERSION).
        if r.value.is_none() && expected == Type::Void {
            return;
        }
        if let Some(v) = &r.value {
            let target = self.enums.returns.get(&self.cur_func()).copied();
            self.check_enum_store(target, Some(&expected), v, &t);
        }
        let cast = expected.accepts(&t, &self.out);
        let params = vec![self.ty(&t), self.ty(&expected)];
        if cast == Cast::Incompatible {
            self.diag(self.strict, ErrorCode::IncompatibleType, span, params);
        } else if self.strict && (cast == Cast::SafeDowncast || cast == Cast::UnsafeDowncast) {
            self.warn(ErrorCode::DangerousConversion, span, params);
        }
    }

    fn if_stmt(&mut self, i: &IfStmt) {
        let (t, f) = self.cond(&i.cond);
        self.narrowed_by(t.clone(), |a| a.body(&i.then_body));
        match &i.else_branch {
            Some(e) => {
                self.narrowed_by(f.clone(), |a| match &e.kind {
                    ElseKind::If(inner) => a.if_stmt(inner),
                    ElseKind::Else(b) => a.body(b),
                });
                // Oracle: after `if (c) … else exit`, what `c` implies holds.
                if let ElseKind::Else(b) = &e.kind
                    && body_exits(b)
                    && !body_exits(&i.then_body)
                    && let Some(frame) = self.narrowings.last_mut()
                {
                    frame.extend(t);
                }
            }
            // Oracle: after `if (c) exit`, what `!c` implies holds.
            None if body_exits(&i.then_body) => {
                if let Some(frame) = self.narrowings.last_mut() {
                    frame.extend(f);
                }
            }
            None => {}
        }
    }

    // -----------------------------------------------------------------------------------------
    // Expressions

    fn expr(&mut self, e: &Expr) -> Type {
        let t = self.expr_inner(e);
        self.set_type(e, t)
    }

    fn ident(&mut self, e: &Expr, name: &str) -> Type {
        let b = self.lookup(name);
        if let Binding::Field(_, n) = &b
            && let Some(s) = self.java_shadow(n)
        {
            self.out.bindings.insert(NodeId::of(e), b.clone());
            return self.record_java_shadow(e, s);
        }
        match &b {
            Binding::Unknown => {
                self.pre_err(
                    ErrorCode::UnknownVariableOrFunction,
                    e.span,
                    vec![name.to_string()],
                );
            }
            Binding::Local(v) => {
                let v = *v;
                self.use_var(v);
                self.out.vars[v].uses += 1;
                if self.deprecated_vars.contains(&v) {
                    self.pre_warn(
                        ErrorCode::AnnotationDeprecatedCall,
                        e.span,
                        vec![name.into()],
                    );
                }
            }
            Binding::Global(g) => {
                let g = *g;
                self.out.globals[g].uses += 1;
                if self.deprecated_globals.contains(&g) {
                    self.pre_warn(
                        ErrorCode::AnnotationDeprecatedCall,
                        e.span,
                        vec![name.into()],
                    );
                }
            }
            Binding::Function(f) => {
                let f = *f;
                // A self-reference inside the function does not count as a use.
                if self.cur_func() != f {
                    self.out.funcs[f].uses += 1;
                }
                if self.out.funcs[f]
                    .annotations
                    .iter()
                    .any(|a| a == "deprecated")
                {
                    self.pre_warn(
                        ErrorCode::AnnotationDeprecatedCall,
                        e.span,
                        vec![name.into()],
                    );
                }
            }
            Binding::System(n)
                if n == "fileRead"
                    || matches!(self.host_function(n), FunctionLookup::Found(f) if f.file_argument) =>
            {
                // Used as a value (calls are handled by `call`).
                self.pre_err(ErrorCode::FilePathExpected, e.span, vec![]);
            }
            Binding::System(n) if n == "arrayToSet" && self.version < 4 => {
                // Oracle: v1–3 have no legacy `arrayToSet`; the reference's generated Java
                // does not compile, whether the function is called or used as a value.
                self.err(ErrorCode::CompileJava, e.span, vec![]);
            }
            _ => {}
        }
        let t = self.binding_type(&b);
        self.out.bindings.insert(NodeId::of(e), b);
        t
    }

    fn expr_inner(&mut self, e: &Expr) -> Type {
        match &e.kind {
            ExprKind::Error => Type::Any,
            ExprKind::Number(n) => match n.value {
                NumberValue::Integer(_) => Type::Int,
                NumberValue::Real(_) => Type::Real,
                NumberValue::BigInteger(_) => Type::Big,
            },
            ExprKind::String(_) => Type::Str,
            ExprKind::Template(parts) => {
                for p in parts {
                    if let TemplatePart::Expr(x) = p {
                        self.expr(x);
                    }
                }
                Type::Str
            }
            ExprKind::Bool(_) => Type::Bool,
            ExprKind::Null => Type::Null,
            ExprKind::Ident(name) => {
                let t = self.ident(e, name);
                self.narrowed(e).unwrap_or(t)
            }
            ExprKind::This => {
                let b = match self.class_ctx {
                    Some(c) if !c.is_static => Binding::This,
                    _ => {
                        self.pre_err(
                            ErrorCode::UnknownVariableOrFunction,
                            e.span,
                            vec!["this".into()],
                        );
                        Binding::Unknown
                    }
                };
                let t = self.binding_type(&b);
                self.out.bindings.insert(NodeId::of(e), b);
                t
            }
            ExprKind::Class => {
                let b = match self.class_ctx {
                    Some(c) => Binding::ThisClass(c.class),
                    None => {
                        self.pre_err(
                            ErrorCode::UnknownVariableOrFunction,
                            e.span,
                            vec!["class".into()],
                        );
                        Binding::Unknown
                    }
                };
                let t = self.binding_type(&b);
                self.out.bindings.insert(NodeId::of(e), b);
                t
            }
            ExprKind::Super => {
                let b = match self.class_ctx {
                    Some(c) => Binding::Super(c.class),
                    None => Binding::Unknown,
                };
                let t = self.binding_type(&b);
                self.out.bindings.insert(NodeId::of(e), b);
                t
            }
            // Legacy spec §6.3: v1–3 literals are (untyped) legacy arrays.
            ExprKind::Array(items) if self.version < 4 => {
                for x in items {
                    self.expr(x);
                }
                Type::Array(Box::new(Type::Any))
            }
            ExprKind::Map(entries) if self.version < 4 => {
                for en in entries {
                    self.expr(&en.key);
                    self.expr(&en.value);
                }
                Type::Array(Box::new(Type::Any))
            }
            ExprKind::Array(items) => {
                let ts: Vec<Type> = items.iter().map(|x| self.expr(x)).collect();
                Type::Array(Box::new(if ts.is_empty() {
                    Type::Empty
                } else {
                    Type::union(ts)
                }))
            }
            ExprKind::Map(entries) => {
                let mut ks = Vec::new();
                let mut vs = Vec::new();
                for en in entries {
                    ks.push(self.expr(&en.key));
                    vs.push(self.expr(&en.value));
                }
                if ks.is_empty() {
                    Type::Map(Box::new(Type::Empty), Box::new(Type::Empty))
                } else {
                    Type::Map(Box::new(Type::union(ks)), Box::new(Type::union(vs)))
                }
            }
            ExprKind::Set(items) => {
                let mut ts = Vec::new();
                for it in items {
                    match it {
                        SetItem::Value(x) => ts.push(self.expr(x)),
                        SetItem::Range(a, b) => {
                            self.expr(a);
                            self.expr(b);
                            ts.push(Type::Int);
                        }
                    }
                }
                Type::Set(Box::new(if ts.is_empty() {
                    Type::Empty
                } else {
                    Type::union(ts)
                }))
            }
            ExprKind::Interval(i) => self.interval(e, i),
            ExprKind::Object(fields) => {
                for f in fields {
                    self.expr(&f.value);
                }
                Type::Object
            }
            ExprKind::Paren(inner) => self.expr(inner),
            ExprKind::Unary {
                op,
                operand,
                op_span,
            } => self.unary(e, *op, *op_span, operand),
            ExprKind::Postfix {
                op,
                operand,
                op_span,
            } => self.postfix(e, *op, *op_span, operand),
            ExprKind::Binary {
                op,
                op_span,
                left,
                right,
            } => self.binary(e, *op, *op_span, left, right),
            ExprKind::Ternary {
                cond,
                then,
                otherwise,
            } => {
                let (t, f) = self.cond(cond);
                let a = self.narrowed_by(t, |s| s.expr(then));
                let b = self.narrowed_by(f, |s| s.expr(otherwise));
                // Nesting through the branches only (a branch that is itself a ternary,
                // parentheses aside); reported by the ternary reaching 65
                // (`LeekTernaire.java:414-420`).
                let depth = 1 + [then, otherwise]
                    .iter()
                    .map(|x| {
                        let x = strip_parens(x);
                        match x.kind {
                            ExprKind::Ternary { .. } => {
                                self.ternary_depth.get(&NodeId::of(x)).copied().unwrap_or(0)
                            }
                            _ => 0,
                        }
                    })
                    .max()
                    .unwrap_or(0);
                self.ternary_depth.insert(NodeId::of(e), depth);
                if depth == MAX_TERNARY_DEPTH + 1 {
                    self.err(ErrorCode::CodeTooLarge, e.span, vec![String::new()]);
                }
                let a = if a == Type::Void { Type::Null } else { a };
                let b = if b == Type::Void { Type::Null } else { b };
                Type::union(vec![a, b])
            }
            ExprKind::Cast { expr, ty } => {
                let t = self.expr(expr);
                let target = self.type_of_expr(ty);
                let cast = target.accepts(&t, &self.out);
                if cast == Cast::Equals {
                    let params = vec![self.text(expr.span), self.ty(&target)];
                    self.warn(ErrorCode::UselessCast, e.span, params);
                } else if cast == Cast::Incompatible {
                    let params = vec![self.text(expr.span), self.ty(&t), self.ty(&target)];
                    self.err(ErrorCode::ImpossibleCastValues, e.span, params);
                }
                target
            }
            ExprKind::Call { callee, args } => self.call(e, callee, args),
            ExprKind::Index {
                target,
                index,
                optional,
            } => {
                let ct = self.expr(target);
                let kt = self.expr(index);
                if matches!(target.kind, ExprKind::This)
                    && let ExprKind::String(k) = &index.kind
                    && let Type::Instance(c) = ct
                    && self.field_info(c, &k.value, false).is_some()
                    && let Some(s) = self.java_shadow(&k.value)
                {
                    return self.record_java_shadow(e, s);
                }
                self.index_checks(target, &ct, Some((index, &kt)));
                let mut t = index_result(&ct, self.strict);
                if let Some(n) = self.narrowed(e) {
                    t = n;
                }
                if *optional {
                    t = t.nullable();
                }
                t
            }
            ExprKind::Slice {
                target,
                start,
                end,
                step,
                optional,
                ..
            } => {
                let ct = self.expr(target);
                let st = start.as_ref().map(|s| (s, self.expr(s)));
                if let Some(x) = end {
                    self.expr(x);
                }
                if let Some(x) = step {
                    self.expr(x);
                }
                self.index_checks(target, &ct, st.as_ref().map(|(s, t)| (&***s, t)));
                let t = match ct {
                    Type::Str => Type::Str,
                    Type::Array(_) => ct.clone(),
                    Type::Interval(_) => Type::Array(Box::new(Type::Real)),
                    _ => Type::Any,
                };
                if *optional { t.nullable() } else { t }
            }
            ExprKind::Member {
                object,
                name,
                optional,
            } => {
                let t = self.member(e, object, name);
                let t = self.generic_field(object, &name.name).unwrap_or(t);
                let t = self.narrowed(e).unwrap_or(t);
                if *optional { t.nullable() } else { t }
            }
            ExprKind::Function(f) => self.function_expr(e, f),
            ExprKind::Lambda(l) => self.lambda(e, l),
            ExprKind::Match(m) => {
                self.expr(&m.subject);
                let mut ts = Vec::new();
                for arm in &m.arms {
                    if let Some(ps) = &arm.patterns {
                        for p in ps {
                            self.expr(p);
                        }
                    }
                    ts.push(self.expr(&arm.value));
                }
                if self.v5() && m.arms.iter().all(|a| a.patterns.is_some()) {
                    let cases: Vec<&Expr> = m
                        .arms
                        .iter()
                        .flat_map(|a| a.patterns.iter().flatten())
                        .collect();
                    self.check_exhaustive(&m.subject, &cases, e.span);
                }
                Type::union(ts)
            }
        }
    }

    fn interval(&mut self, e: &Expr, i: &IntervalLit) -> Type {
        let lt = i.lower.as_ref().map(|x| self.expr(x));
        let ut = i.upper.as_ref().map(|x| self.expr(x));
        // INTERVAL_INFINITE_CLOSED (spec syntax §9.5 rule 26).
        let both_absent = i.lower.is_none() && i.upper.is_none();
        let empty_literal = both_absent && i.lower_closed && i.upper_closed;
        if !empty_literal {
            if i.lower_closed && infinite_bound(i.lower.as_deref(), false) {
                let p = i
                    .lower
                    .as_ref()
                    .map_or_else(|| "∞".to_string(), |x| self.text(x.span));
                self.err(ErrorCode::IntervalInfiniteClosed, e.span, vec![p]);
            }
            if i.upper_closed && infinite_bound(i.upper.as_deref(), true) {
                let p = i
                    .upper
                    .as_ref()
                    .map_or_else(|| "∞".to_string(), |x| self.text(x.span));
                self.err(ErrorCode::IntervalInfiniteClosed, e.span, vec![p]);
            }
        }
        if both_absent {
            return if empty_literal {
                Type::Interval(Box::new(Type::Empty))
            } else {
                Type::Interval(Box::new(Type::Real))
            };
        }
        // Infinite literal bounds count as absent (oracle: `]-∞..5]` is an integer interval).
        let lt = if infinite_bound(i.lower.as_deref(), false) {
            None
        } else {
            lt
        };
        let ut = if infinite_bound(i.upper.as_deref(), true) {
            None
        } else {
            ut
        };
        let is_real = |t: &Option<Type>| matches!(t, Some(Type::Real));
        let is_int = |t: &Option<Type>| matches!(t, Some(Type::Int));
        if is_real(&lt) || is_real(&ut) || i.lower.is_none() && i.upper.is_none() {
            Type::Interval(Box::new(Type::Real))
        } else if is_int(&lt) || is_int(&ut) {
            Type::Interval(Box::new(Type::Int))
        } else {
            Type::Interval(Box::new(Type::Any))
        }
    }

    fn index_checks(&mut self, target: &Expr, ct: &Type, key: Option<(&Expr, &Type)>) {
        let indexable = |t: &Type| -> Option<bool> {
            match t {
                Type::Any => None,
                Type::Str
                | Type::Array(_)
                | Type::Map(..)
                | Type::Object
                | Type::Instance(_)
                | Type::ClassValue(_) => Some(true),
                _ => Some(false),
            }
        };
        let members = ct.members();
        let flags: Vec<Option<bool>> = members.iter().map(indexable).collect();
        let all = flags.iter().all(|f| *f == Some(true));
        let none = flags.iter().all(|f| *f == Some(false));
        let text = self.text(target.span);
        // Oracle: an `any` container too (`any a = [1]; a[0]`).
        if self.strict && !all {
            self.warn(
                ErrorCode::MayNotBeIndexable,
                target.span,
                vec![text, self.ty(ct)],
            );
        } else if none && !ct.is_any() {
            self.warn(
                ErrorCode::NotIndexable,
                target.span,
                vec![text, self.ty(ct)],
            );
        }
        if let Some((k, kt)) = key {
            let expected = match ct {
                Type::Array(_) | Type::Str | Type::Interval(_) => Some(Type::Int),
                Type::Map(kk, _) => Some((**kk).clone()),
                Type::Object | Type::Instance(_) | Type::ClassValue(_) => Some(Type::Str),
                Type::Any | Type::Union(_) => None,
                _ => Some(Type::Void),
            };
            // Oracle: the key type of an empty map literal is `void`.
            let expected = expected.map(|t| if t == Type::Empty { Type::Void } else { t });
            if let Some(exp) = expected {
                let cast = exp.accepts(kt, &self.out);
                if cast == Cast::Incompatible {
                    let params = vec![self.ty(kt), self.ty(&exp)];
                    self.warn(ErrorCode::IncompatibleType, k.span, params);
                } else if self.strict && cast == Cast::UnsafeDowncast {
                    let params = vec![self.ty(kt), self.ty(&exp)];
                    self.warn(ErrorCode::DangerousConversion, k.span, params);
                }
            }
        }
    }

    fn function_expr(&mut self, e: &Expr, f: &FunctionExpr) -> Type {
        let parent = self.cur_func();
        let id = self.new_func(FuncKind::Anonymous, String::new(), Some(parent));
        self.out.func_nodes.insert(NodeId::of(f), id);
        let (min, max) = arity(&f.params);
        self.out.funcs[id].min_args = min;
        self.out.funcs[id].max_args = max;
        let ret = f.ret.as_ref().map(|r| self.type_of_expr(r));
        if let Some(r) = &ret {
            self.out.funcs[id].ret = r.clone();
            self.out.funcs[id].ret_declared = true;
        }
        self.fstack.push(FCtx {
            func: id,
            scope_base: self.scopes.len(),
            kind: FuncKind::Anonymous,
        });
        self.begin_scope();
        self.params(&f.params, false);
        self.ret_stack.push(ret.clone());
        self.returned.push(Vec::new());
        self.stmts(&f.body.statements);
        self.returned.pop();
        self.ret_stack.pop();
        self.end_scope();
        self.fstack.pop();
        let _ = e;
        let params = self.out.funcs[id]
            .params
            .iter()
            .map(|v| self.out.vars[*v].ty.clone())
            .collect();
        Type::Function(Box::new(FnType {
            params,
            min,
            max,
            ret: ret.unwrap_or(Type::Any),
        }))
    }

    fn lambda(&mut self, e: &Expr, l: &LambdaExpr) -> Type {
        let parent = self.cur_func();
        let id = self.new_func(FuncKind::Lambda, String::new(), Some(parent));
        self.out.func_nodes.insert(NodeId::of(l), id);
        let n = l.params.len();
        self.out.funcs[id].min_args = n;
        self.out.funcs[id].max_args = n;
        let ret = l.ret.as_ref().map(|r| self.type_of_expr(r));
        if let Some(r) = &ret {
            self.out.funcs[id].ret = r.clone();
            self.out.funcs[id].ret_declared = true;
        }
        self.fstack.push(FCtx {
            func: id,
            scope_base: self.scopes.len(),
            kind: FuncKind::Lambda,
        });
        self.begin_scope();
        let mut seen: Vec<&str> = Vec::new();
        let mut ptypes = Vec::new();
        for p in &l.params {
            if seen.contains(&p.name.name.as_str()) {
                self.pre_err(
                    ErrorCode::ParameterNameUnavailable,
                    p.name.span,
                    vec![p.name.name.clone()],
                );
            }
            seen.push(&p.name.name);
            let declared = p.ty.as_ref().map(|t| self.type_of_expr(t));
            ptypes.push(declared.clone().unwrap_or(Type::Any));
            let v = self.declare(&p.name, VarKind::Param, declared, false, false);
            self.tag_var(v, p.ty.as_ref());
            // Lambda parameters are never reported unused.
            self.out.vars[v].uses += 1;
            self.out.decls.insert(NodeId::of(p), v);
            self.out.funcs[id].params.push(v);
        }
        self.ret_stack
            .push(ret.clone().or(Some(Type::Any)).filter(|_| ret.is_some()));
        self.returned.push(Vec::new());
        let body_t = match &l.body {
            LambdaBody::Expr(x) => self.expr(x),
            LambdaBody::Block(b) => {
                self.stmts(&b.statements);
                Type::Any
            }
        };
        self.returned.pop();
        self.ret_stack.pop();
        self.end_scope();
        self.fstack.pop();
        let _ = e;
        // Oracle: calling a lambda yields `any` unless its return type is declared
        // (`Array<integer> a = (=> [1, 2])()` checks the content).
        let _ = body_t;
        let ret_t = ret.unwrap_or(Type::Any);
        Type::Function(Box::new(FnType {
            params: ptypes,
            min: n,
            max: n,
            ret: ret_t,
        }))
    }

    fn unary(&mut self, e: &Expr, op: UnaryOp, op_span: Span, operand: &Expr) -> Type {
        match op {
            UnaryOp::New => {
                let t = self.expr(operand);
                match (&operand.kind, &t) {
                    (ExprKind::Ident(_), Type::ClassValue(Some(ClassRef::User(c))))
                        if self.out.classes[*c].enum_info.is_some() =>
                    {
                        let name = self.out.classes[*c].name.clone();
                        self.err(ErrorCode::EnumRestricted, e.span, vec![name]);
                        Type::Any
                    }
                    (ExprKind::Ident(_), Type::ClassValue(Some(ClassRef::User(c)))) => {
                        let c = *c;
                        self.constructor_checks(c, 0, operand.span);
                        Type::Instance(c)
                    }
                    (ExprKind::Call { callee, .. }, _)
                        if self.enum_class_value(callee).is_some() =>
                    {
                        let c = self.enum_class_value(callee).unwrap_or_default();
                        let name = self.out.classes[c].name.clone();
                        self.err(ErrorCode::EnumRestricted, e.span, vec![name]);
                        Type::Any
                    }
                    (ExprKind::Call { .. }, _) => t,
                    (_, Type::ClassValue(Some(ClassRef::User(c)))) => Type::Instance(*c),
                    // `new C(args).f` parses as `new (C(args).f)`: the member of the instance.
                    (ExprKind::Member { object, name, .. }, _)
                        if self.constructed_field(object, &name.name) =>
                    {
                        t
                    }
                    _ => Type::Any,
                }
            }
            UnaryOp::Ref => {
                if self.version >= 2 {
                    self.pre_warn(ErrorCode::ReferenceDeprecated, op_span, vec![]);
                }
                self.expr(operand);
                Type::Any
            }
            UnaryOp::Not | UnaryOp::NotKeyword => {
                self.expr(operand);
                Type::Bool
            }
            UnaryOp::Neg => {
                let t = self.expr(operand);
                match t {
                    Type::Int | Type::Real | Type::Big => t,
                    Type::Bool | Type::Null => Type::Int,
                    _ => Type::Any,
                }
            }
            UnaryOp::BitNot => {
                let t = self.expr(operand);
                if t == Type::Big {
                    Type::Big
                } else if self.v5() && t.is_any() {
                    // Oracle: v5 promotes the bit operators on `any` to big integers.
                    Type::union(vec![Type::Int, Type::Big])
                } else {
                    Type::Int
                }
            }
            UnaryOp::PreInc | UnaryOp::PreDec => {
                let t = self.expr(operand);
                self.java_shadow_write(e, strip_non_null(operand), false, true);
                self.incdec_checks(
                    e,
                    op_span,
                    operand,
                    &t,
                    if op == UnaryOp::PreInc { "++" } else { "--" },
                );
                t
            }
        }
    }

    fn postfix(&mut self, e: &Expr, op: PostfixOp, op_span: Span, operand: &Expr) -> Type {
        let t = self.expr(operand);
        match op {
            PostfixOp::NonNull => {
                if !t.can_be_null() && !matches!(operand.kind, ExprKind::Error) {
                    let params = vec![self.text(operand.span), self.ty(&t)];
                    self.warn(ErrorCode::UselessNonNullAssertion, e.span, params);
                }
                t.without_null()
            }
            PostfixOp::Inc | PostfixOp::Dec => {
                self.java_shadow_write(e, strip_non_null(operand), false, false);
                self.incdec_checks(
                    e,
                    op_span,
                    operand,
                    &t,
                    if op == PostfixOp::Inc { "++" } else { "--" },
                );
                t
            }
        }
    }

    fn incdec_checks(&mut self, e: &Expr, _op_span: Span, operand: &Expr, t: &Type, op: &str) {
        self.purity_assignment(e.span, operand);
        self.check_enum_update(strip_parens(strip_non_null(operand)), e.span);
        let target = strip_non_null(operand);
        if self.is_function_name(target) {
            self.pre_err(ErrorCode::CannotRedefineFunction, e.span, vec![]);
            return;
        }
        match self.final_target(target) {
            Some(true) => {
                self.err(ErrorCode::CannotAssignFinalField, e.span, vec![]);
                return;
            }
            Some(false) => {
                self.err(ErrorCode::CannotAssignFinalValue, e.span, vec![]);
                return;
            }
            None => {}
        }
        if !self.is_lvalue(target) {
            self.err(ErrorCode::CantAssignValue, e.span, vec![]);
            return;
        }
        let num = Type::union(vec![Type::Int, Type::Real]);
        if num.accepts(t, &self.out) == Cast::Incompatible {
            let params = vec![op.to_string(), self.text(operand.span), self.ty(t)];
            self.diag(
                self.strict,
                ErrorCode::UnaryOperatorIncompatibleType,
                e.span,
                params,
            );
        }
    }

    fn is_function_name(&self, target: &Expr) -> bool {
        matches!(
            self.out.bindings.get(&NodeId::of(target)),
            Some(Binding::Function(_) | Binding::System(_))
        )
    }

    /// For an increment target: `Some(true)` → final field (member access or static),
    /// `Some(false)` → other final value, `None` → not final.
    fn final_target(&self, target: &Expr) -> Option<bool> {
        match &target.kind {
            ExprKind::Ident(_) => match self.out.bindings.get(&NodeId::of(target)) {
                Some(Binding::StaticField(c, n)) => self
                    .field_info(*c, n, true)
                    .filter(|f| f.1.is_final)
                    .map(|_| true),
                Some(Binding::Field(c, n)) => self
                    .field_info(*c, n, false)
                    .filter(|f| f.1.is_final)
                    .map(|_| false),
                _ => None,
            },
            ExprKind::Member { object, name, .. } => {
                self.member_final(object, &name.name).then_some(true)
            }
            _ => None,
        }
    }

    /// Whether `object.name` designates a final field (statically known).
    fn member_final(&self, object: &Expr, name: &str) -> bool {
        let ot = self
            .out
            .types
            .get(&NodeId::of(object))
            .cloned()
            .unwrap_or(Type::Any);
        match ot {
            Type::Instance(c) => self
                .field_info(c, name, false)
                .is_some_and(|f| f.1.is_final),
            Type::ClassValue(Some(ClassRef::User(c))) => {
                self.field_info(c, name, true).is_some_and(|f| f.1.is_final)
                    || self.builtin_final(object, name)
            }
            _ => self.builtin_final(object, name),
        }
    }

    /// Final static fields of built-in classes (`Integer.MAX_VALUE`, v5 `Math.PI`, …).
    fn builtin_final(&self, object: &Expr, name: &str) -> bool {
        let reflection = matches!(
            name,
            "name" | "fields" | "staticFields" | "methods" | "staticMethods" | "super"
        );
        match self.out.bindings.get(&NodeId::of(object)) {
            Some(Binding::Class(_) | Binding::BuiltinClass(_)) if reflection => true,
            Some(Binding::BuiltinClass(b)) => matches!(
                (b.as_str(), name),
                ("Integer" | "Real", "MIN_VALUE" | "MAX_VALUE") | ("Math", "PI" | "E" | "Infinity")
            ),
            _ => false,
        }
    }

    fn is_lvalue(&self, target: &Expr) -> bool {
        match &target.kind {
            ExprKind::Ident(_) => matches!(
                self.out.bindings.get(&NodeId::of(target)),
                Some(
                    Binding::Local(_)
                        | Binding::Global(_)
                        | Binding::Field(..)
                        | Binding::StaticField(..)
                        | Binding::Unknown
                ) | None
            ),
            ExprKind::Index { optional, .. } => !optional,
            ExprKind::Member {
                optional,
                object,
                name,
            } => {
                let method_ref = match self.out.bindings.get(&NodeId::of(&**object)) {
                    Some(Binding::Class(c)) => {
                        self.field_info(*c, &name.name, true).is_none()
                            && (!self.method_info(*c, &name.name, true).is_empty()
                                || !self.method_info(*c, &name.name, false).is_empty())
                    }
                    _ => false,
                };
                !optional && !matches!(object.kind, ExprKind::Error) && !method_ref
            }
            ExprKind::Postfix {
                op: PostfixOp::NonNull,
                operand,
                ..
            } => self.is_lvalue(operand),
            _ => false,
        }
    }

    fn target_declared_type(&self, target: &Expr) -> Option<Type> {
        let inferred = |declared: &Option<Type>, ty: &Type| -> Option<Type> {
            match declared {
                Some(d) => Some(d.clone()),
                // Strict mode: an untyped variable has its initialiser's type.
                None if self.strict && !ty.is_any() => Some(ty.clone()),
                None => None,
            }
        };
        match &target.kind {
            ExprKind::Ident(_) => match self.out.bindings.get(&NodeId::of(target))? {
                Binding::Local(v) => inferred(&self.out.vars[*v].declared, &self.out.vars[*v].ty),
                // Oracle: assignments to an untyped global are not checked (its slot still
                // takes the initialiser's type in strict mode).
                Binding::Global(g) => self.out.globals[*g].declared.clone(),
                Binding::Field(c, n) => self.field_info(*c, n, false)?.1.declared,
                Binding::StaticField(c, n) => self.field_info(*c, n, true)?.1.declared,
                _ => None,
            },
            ExprKind::Member { object, name, .. } => {
                let ot = self.out.types.get(&NodeId::of(&**object)).cloned()?;
                match ot {
                    Type::Instance(c) => self.field_info(c, &name.name, false)?.1.declared,
                    Type::ClassValue(Some(ClassRef::User(c))) => {
                        self.field_info(c, &name.name, true)?.1.declared
                    }
                    _ => None,
                }
            }
            ExprKind::Index { target: t, .. } => {
                let ct = self.out.types.get(&NodeId::of(&**t)).cloned()?;
                match ct {
                    // Oracle: elements of empty literals are `void`; a map entry may be null.
                    Type::Array(e) if *e == Type::Empty => Some(Type::Void),
                    Type::Array(e) if *e != Type::Any => Some(*e),
                    Type::Map(_, v) if *v == Type::Empty => Some(Type::Null),
                    Type::Map(_, v) if *v != Type::Any => Some(v.nullable()),
                    // Strict: an element of `null` accepts nothing.
                    Type::Null if self.strict => Some(Type::Void),
                    _ => None,
                }
            }
            ExprKind::Postfix {
                op: PostfixOp::NonNull,
                operand,
                ..
            } => self.target_declared_type(operand),
            _ => None,
        }
    }

    fn binary(&mut self, e: &Expr, op: BinaryOp, op_span: Span, left: &Expr, right: &Expr) -> Type {
        use BinaryOp::*;
        if op.is_assignment() {
            return self.assignment(e, op, left, right);
        }
        let lt = self.expr(left);
        let rt = match op {
            // The right operand runs where the left one is true (`&&`) or false (`||`).
            And | Or => {
                let (t, f) = self.narrowings_of(left);
                let n = if op == And { t } else { f };
                self.narrowed_by(n, |s| s.expr(right))
            }
            _ => self.expr(right),
        };
        match op {
            StrictEq | StrictNe | Eq | Ne | Is | IsNot => {
                // Legacy spec §1.6: v1–3 neither deprecate `===` nor warn on a loose `==`.
                if matches!(op, StrictEq | StrictNe) && self.version >= 4 {
                    self.warn(ErrorCode::TripleEqualsDeprecated, op_span, vec![]);
                }
                let loose = self.version < 4 && matches!(op, Eq | Ne);
                // Oracle (bcc97d9): v5 reads a missing element as null.
                let is_cell = |x: &Expr| {
                    matches!(
                        strip_parens(x).kind,
                        ExprKind::Index {
                            optional: false,
                            ..
                        }
                    )
                };
                let null_cell = self.v5()
                    && (is_cell(left) && rt == Type::Null || is_cell(right) && lt == Type::Null);
                if !loose && !null_cell && lt.accepts(&rt, &self.out) == Cast::Incompatible {
                    let code = if matches!(op, StrictEq | Eq | Is) {
                        ErrorCode::ComparisonAlwaysFalse
                    } else {
                        ErrorCode::ComparisonAlwaysTrue
                    };
                    let params = vec![self.ty(&lt), self.ty(&rt)];
                    self.warn(code, e.span, params);
                }
                Type::Bool
            }
            Lt | Le | Gt | Ge => {
                self.unknown_operator(e, op_span, &lt, &rt);
                Type::Bool
            }
            // Oracle (v4): a bitwise operator with a big integer operand is a big integer one
            // even when the other operand is untyped (`(1L << k) | n` keeps all the bits),
            // and a shift of a big integer is one whatever the count.
            BitAnd | BitOr | BitXor
                if lt.without_null() == Type::Big || rt.without_null() == Type::Big =>
            {
                self.unknown_operator(e, op_span, &lt, &rt);
                Type::Big
            }
            Shl | Shr | UShr if lt.without_null() == Type::Big => {
                self.unknown_operator(e, op_span, &lt, &rt);
                Type::Big
            }
            Sub | Mul | Div | Pow | Mod | BitAnd | BitOr | BitXor | Shl | Shr | UShr => {
                self.unknown_operator(e, op_span, &lt, &rt);
                let aop = match op {
                    Sub => ArithOp::Sub,
                    Mul => ArithOp::Mul,
                    Div => ArithOp::Div,
                    Pow => ArithOp::Pow,
                    Mod => ArithOp::Mod,
                    Shl | Shr | UShr => ArithOp::Shift,
                    _ => ArithOp::IntLike,
                };
                // Oracle (LeekScript 7d80a61): v5 types `\` and the bit operators on `any`
                // (the shifted value for a shift) `integer | big_integer`.
                let promoted = match aop {
                    ArithOp::IntLike => lt.is_any() || rt.is_any(),
                    ArithOp::Shift => lt.is_any(),
                    _ => false,
                };
                if self.v5() && promoted {
                    return Type::union(vec![Type::Int, Type::Big]);
                }
                arith_result(aop, &lt, &rt)
            }
            Add => arith_result(ArithOp::Add, &lt, &rt),
            IntDiv if self.v5() && (lt.is_any() || rt.is_any()) => {
                Type::union(vec![Type::Int, Type::Big])
            }
            IntDiv => arith_result(ArithOp::IntLike, &lt, &rt),
            And | Or | Xor | In | NotIn => Type::Bool,
            Instanceof => Type::Bool,
            Coalesce => {
                if !lt.can_be_null() {
                    lt
                } else if lt == Type::Null {
                    rt
                } else if let Type::Union(_) = lt {
                    Type::union(vec![lt.without_null(), rt])
                } else {
                    Type::union(vec![lt, rt])
                }
            }
            Elvis => Type::Any,
            UnmappedShl3 => lt,
            _ => Type::Any,
        }
    }

    fn unknown_operator(&mut self, e: &Expr, op_span: Span, lt: &Type, rt: &Type) {
        if !numeric_castable(lt, &self.out) || !numeric_castable(rt, &self.out) {
            let params = vec![self.text(op_span), self.ty(lt), self.ty(rt)];
            self.warn(ErrorCode::UnknownOperator, e.span, params);
        }
    }

    /// The type check the reference still makes on an assignment it refuses (a function
    /// name, a final field, a non-assignable target): an incompatible `=` also warns
    /// `ASSIGNMENT_INCOMPATIBLE_TYPE` against the target's type.
    fn refused_assignment_type(
        &mut self,
        e: &Expr,
        op: BinaryOp,
        left: &Expr,
        right: &Expr,
        lt: &Type,
        rt: &Type,
    ) {
        if op == BinaryOp::Assign && !lt.is_any() && lt.accepts(rt, &self.out) == Cast::Incompatible
        {
            let params = vec![
                self.text(right.span),
                self.ty(rt),
                self.text(left.span),
                self.ty(lt),
            ];
            self.warn(ErrorCode::AssignmentIncompatibleType, e.span, params);
        }
    }

    fn assignment(&mut self, e: &Expr, op: BinaryOp, left: &Expr, right: &Expr) -> Type {
        use BinaryOp::*;
        let lt = self.expr(left);
        let rt = self.expr(right);
        let target = strip_non_null(left);
        self.java_shadow_write(e, target, op == Assign, false);
        self.forget_narrowing(target);
        if self.flow
            && op == Assign
            && let Some(k) = self.narrow_key(target)
        {
            let decl = match self.out.bindings.get(&NodeId::of(strip_parens(target))) {
                Some(Binding::Local(v)) => Some(self.out.vars[*v].ty.clone()),
                Some(Binding::Global(g)) => Some(self.out.globals[*g].ty.clone()),
                _ => None,
            };
            if let Some(t) = decl.and_then(|d| self.assigned_type(&d, &rt))
                && let Some(frame) = self.narrowings.last_mut()
            {
                frame.push((k, t));
            }
        }
        self.purity_assignment(e.span, left);
        if self.is_function_name(target) {
            self.pre_err(ErrorCode::CannotRedefineFunction, e.span, vec![]);
            self.refused_assignment_type(e, op, left, right, &lt, &rt);
            return lt;
        }
        // Final members.
        let in_ctor = self.class_ctx.is_some_and(|c| c.in_constructor);
        let final_err = match &target.kind {
            ExprKind::Ident(_) => match self.out.bindings.get(&NodeId::of(target)) {
                Some(Binding::StaticField(c, n)) => {
                    self.field_info(*c, n, true).is_some_and(|f| f.1.is_final)
                }
                Some(Binding::Field(c, n)) => {
                    !in_ctor && self.field_info(*c, n, false).is_some_and(|f| f.1.is_final)
                }
                _ => false,
            },
            ExprKind::Member { object, name, .. } => {
                let ot = self
                    .out
                    .types
                    .get(&NodeId::of(&**object))
                    .cloned()
                    .unwrap_or(Type::Any);
                match ot {
                    Type::Instance(c) => {
                        let is_this = matches!(object.kind, ExprKind::This);
                        self.field_info(c, &name.name, false)
                            .is_some_and(|f| f.1.is_final)
                            && !(in_ctor && is_this)
                    }
                    Type::ClassValue(Some(ClassRef::User(c))) => {
                        self.field_info(c, &name.name, true)
                            .is_some_and(|f| f.1.is_final)
                            || self.builtin_final(object, &name.name)
                    }
                    _ => self.builtin_final(object, &name.name),
                }
            }
            _ => false,
        };
        if final_err {
            self.err(ErrorCode::CannotAssignFinalField, e.span, vec![]);
            self.refused_assignment_type(e, op, left, right, &lt, &rt);
            return lt;
        }
        if !self.is_lvalue(target) {
            self.err(ErrorCode::CantAssignValue, e.span, vec![]);
            self.refused_assignment_type(e, op, left, right, &lt, &rt);
            return lt;
        }
        let value_t = match op {
            Assign => rt.clone(),
            AddAssign => arith_result(ArithOp::Add, &lt, &rt),
            SubAssign => arith_result(ArithOp::Sub, &lt, &rt),
            MulAssign => arith_result(ArithOp::Mul, &lt, &rt),
            DivAssign => Type::Real,
            PowAssign => arith_result(ArithOp::Pow, &lt, &rt),
            CoalesceAssign => Type::union(vec![lt.clone(), rt.clone()]),
            _ => Type::Any,
        };
        // Oracle (bcc97d9): in v5, `-=`, `*=`, `/=` and `**=` on a value that is not a number
        // give a number.
        let value_t = if self.v5()
            && matches!(op, SubAssign | MulAssign | DivAssign | PowAssign)
            && !lt.is_any()
            && arith_result(ArithOp::Mul, &lt, &rt).is_any()
        {
            Type::union(vec![Type::Real, Type::Int])
        } else {
            value_t
        };
        if self.v5() {
            let target_enum = match self.out.bindings.get(&NodeId::of(strip_parens(target))) {
                Some(Binding::Local(v)) if self.out.vars[*v].declared.is_some() => {
                    self.enums.vars.get(v).copied()
                }
                Some(Binding::Global(g)) => self.enums.globals.get(g).copied(),
                _ => None,
            };
            match op {
                Assign | CoalesceAssign => {
                    // Only a type written in the program counts (not a strict-mode inference).
                    let d = match self.out.bindings.get(&NodeId::of(strip_parens(target))) {
                        Some(Binding::Local(v)) => self.out.vars[*v].declared.clone(),
                        Some(Binding::Global(g)) => self.out.globals[*g].declared.clone(),
                        _ => self.target_declared_type(target),
                    };
                    self.check_enum_store(target_enum, d.as_ref(), right, &rt);
                }
                _ => self.check_enum_update(strip_parens(target), e.span),
            }
        }
        let checked = matches!(
            op,
            Assign | AddAssign | SubAssign | MulAssign | DivAssign | PowAssign | CoalesceAssign
        );
        if checked && let Some(d) = self.target_declared_type(target) {
            let cast = d.accepts(&value_t, &self.out);
            let params = || {
                vec![
                    self.text(right.span),
                    self.ty(&value_t),
                    self.text(left.span),
                    self.ty(&d),
                ]
            };
            if cast == Cast::Incompatible {
                let p = params();
                self.diag(
                    self.strict,
                    ErrorCode::AssignmentIncompatibleType,
                    e.span,
                    p,
                );
            } else if self.strict && (cast == Cast::SafeDowncast || cast == Cast::UnsafeDowncast) {
                let p = params();
                self.warn(ErrorCode::DangerousConversionVariable, e.span, p);
            }
        }
        match op {
            Assign => {
                let d = self.target_declared_type(target).unwrap_or(lt.clone());
                if !rt.can_be_null() {
                    d.without_null()
                } else {
                    d
                }
            }
            AddAssign | SubAssign | MulAssign | PowAssign => value_t,
            CoalesceAssign => lt,
            _ => Type::Any,
        }
    }

    fn member(&mut self, e: &Expr, object: &Expr, name: &Ident) -> Type {
        let as_callee = std::mem::take(&mut self.method_callee);
        let ot = self.expr(object);
        let member = name.name.as_str();
        if member == "class" {
            return match ot {
                Type::Instance(c) => Type::ClassValue(Some(ClassRef::User(c))),
                _ => Type::ClassValue(None),
            };
        }
        let obj_text = self.text(object.span);
        // Oracle (bcc97d9): the debug-size functions are `System` members from v5 only.
        if self.version < 5
            && matches!(member, "getUsedDebug" | "getMaxDebug")
            && matches!(self.out.bindings.get(&NodeId::of(object)), Some(Binding::BuiltinClass(b)) if b == "System")
        {
            self.err(
                ErrorCode::ClassStaticMemberDoesNotExist,
                name.span,
                vec!["System".into(), member.to_string()],
            );
            return Type::Any;
        }
        if as_callee
            && let Type::Instance(c) = ot
            && !self.method_info(c, member, false).is_empty()
        {
            return Type::any_function();
        }
        // `super.x`: a member of `this` seen from the parent class.
        if let ExprKind::Super = object.kind {
            if let Some(Binding::Super(c)) = self.out.bindings.get(&NodeId::of(object)).cloned()
                && let Some(p) = self.out.classes[c].parent
            {
                if let Some((_, f)) = self.field_info(p, member, false) {
                    return f.declared.unwrap_or(Type::Any);
                }
                if !self.method_info(p, member, false).is_empty() {
                    return Type::any_function();
                }
            }
            return Type::Any;
        }
        match &ot {
            Type::Instance(c) => {
                let c = *c;
                if let Some((decl, f)) = self.field_info(c, member, false) {
                    if matches!(object.kind, ExprKind::This)
                        && let Some(s) = self.java_shadow(member)
                    {
                        return self.record_java_shadow(e, s);
                    }
                    self.check_field_access(e, c, decl, &f, false);
                    return f.declared.unwrap_or(Type::Any);
                }
                if !self.method_info(c, member, false).is_empty() {
                    return Type::any_function();
                }
                if self.field_info(c, member, true).is_some()
                    || !self.method_info(c, member, true).is_empty()
                {
                    return Type::Any;
                }
                let cname = self.out.classes[c].name.clone();
                let params = vec![member.to_string(), obj_text, cname];
                self.diag(
                    self.strict,
                    ErrorCode::ClassMemberDoesNotExist,
                    name.span,
                    params.clone(),
                );
                self.diag(
                    self.strict,
                    ErrorCode::ClassMemberDoesNotExist,
                    name.span,
                    params,
                );
                // Oracle: a missing member is typed `null` (calling it is NOT_CALLABLE).
                Type::Null
            }
            Type::ClassValue(Some(ClassRef::User(c))) => {
                let c = *c;
                if let Some((decl, f)) = self.field_info(c, member, true) {
                    // Calling a static field's value: the visibility error is an error.
                    self.static_call_access = as_callee;
                    self.check_field_access(e, c, decl, &f, true);
                    self.static_call_access = false;
                    return f.declared.unwrap_or(Type::Any);
                }
                if !self.method_info(c, member, true).is_empty() {
                    return self.method_value_type(c, member, true);
                }
                if self.out.classes[c].enum_info.is_some()
                    && matches!(member, "values" | "fromValue" | "fromName" | "nameOf")
                {
                    return Type::any_function();
                }
                match member {
                    "name" => return Type::Str,
                    "super" => return Type::ClassValue(None),
                    "fields" | "staticFields" | "methods" | "staticMethods" => {
                        return Type::Array(Box::new(Type::Str));
                    }
                    _ => {}
                }
                if !self.method_info(c, member, false).is_empty() {
                    return Type::any_function();
                }
                let cname = self.out.classes[c].name.clone();
                self.err(
                    ErrorCode::ClassStaticMemberDoesNotExist,
                    name.span,
                    vec![cname, member.to_string()],
                );
                Type::Any
            }
            Type::Any | Type::Object | Type::ClassValue(_) | Type::Union(_) => {
                if ot.is_any() && self.strict {
                    let params = vec![member.to_string(), obj_text, self.ty(&ot)];
                    self.warn(ErrorCode::FieldMayNotExist, name.span, params);
                }
                Type::Any
            }
            Type::Map(..) | Type::Array(_) | Type::Set(_) | Type::Str | Type::Interval(_)
                if self.v5() =>
            {
                Type::any_function()
            }
            Type::Int | Type::Real | Type::Big if self.v5() => Type::any_function(),
            _ => {
                let params = vec![member.to_string(), obj_text, self.ty(&ot)];
                self.diag(
                    self.strict,
                    ErrorCode::ClassMemberDoesNotExist,
                    name.span,
                    params,
                );
                Type::Any
            }
        }
    }

    /// Visibility check of a statically resolved field access (spec syntax §9.5 rules 13–14).
    fn check_field_access(
        &mut self,
        e: &Expr,
        _recv: ClassId,
        decl: ClassId,
        f: &FieldInfo,
        is_static: bool,
    ) {
        if f.access == Access::Public {
            return;
        }
        let from = self.class_ctx.map(|c| c.class);
        let allowed = match from {
            Some(cur) => {
                // Declaring class or one of its ancestors.
                let ancestors = self.out.class_chain(decl);
                if ancestors.contains(&cur) {
                    true
                } else if self.out.class_chain(cur).contains(&decl) {
                    // Descendant: only private refused.
                    f.access != Access::Private
                } else {
                    false
                }
            }
            None => false,
        };
        if allowed {
            return;
        }
        let cname = self.out.classes[decl].name.clone();
        let params = vec![cname, f.name.clone()];
        if is_static {
            let code = if f.access == Access::Private {
                ErrorCode::PrivateStaticField
            } else {
                ErrorCode::ProtectedStaticField
            };
            self.diag(
                self.strict || self.v5() || self.static_call_access,
                code,
                e.span,
                params,
            );
        } else {
            let code = if f.access == Access::Private {
                ErrorCode::PrivateField
            } else {
                ErrorCode::ProtectedField
            };
            self.err(code, e.span, params);
        }
    }

    fn constructor_checks(&mut self, c: ClassId, n: usize, span: Span) {
        // Spec syntax §9.5 rule 22.
        let ctors = self.out.classes[c].constructors.clone();
        let own = !ctors.is_empty();
        let inherited = if ctors.is_empty() {
            // Constructors are inherited.
            let mut found = Vec::new();
            for pc in self.out.class_chain(c).into_iter().skip(1) {
                if !self.out.classes[pc].constructors.is_empty() {
                    found = self.out.classes[pc].constructors.clone();
                    break;
                }
            }
            found
        } else {
            ctors
        };
        let cname = self.out.classes[c].name.clone();
        if inherited.is_empty() {
            if n > 0 {
                // Implicit 0-ary constructor only; extra arguments are dropped at run time.
            }
            return;
        }
        let matching: Vec<&MethodInfo> = inherited
            .iter()
            .filter(|k| k.min <= n && n <= k.max)
            .collect();
        let Some(k) = matching.first() else {
            if n == 0 {
                return;
            }
            // Arity fallback n-1… at run time; statically an error only when nothing fits.
            if inherited.iter().any(|k| k.min <= n) {
                return;
            }
            self.err(ErrorCode::UnknownConstructor, span, vec![cname]);
            return;
        };
        let from = self.class_ctx.map(|x| x.class);
        if !own {
            return;
        }
        match k.access {
            Access::Private if from != Some(c) => {
                self.err(ErrorCode::PrivateConstructor, span, vec![cname]);
            }
            Access::Protected if !from.is_some_and(|f| self.out.class_chain(f).contains(&c)) => {
                self.err(ErrorCode::ProtectedConstructor, span, vec![cname]);
            }
            _ => {}
        }
    }

    fn call(&mut self, e: &Expr, callee: &Expr, args: &[Expr]) -> Type {
        let n = args.len();
        // Super constructor call.
        if let ExprKind::Super = callee.kind {
            self.expr(callee);
            let arg_ts: Vec<Type> = args.iter().map(|a| self.expr(a)).collect();
            let _ = arg_ts;
            match self.class_ctx {
                Some(c) if c.is_static => {
                    self.err(ErrorCode::SuperNotAvailableParent, callee.span, vec![]);
                }
                Some(c) if !c.in_constructor => {
                    self.warn(ErrorCode::SuperNotAvailableParent, callee.span, vec![]);
                }
                Some(c) => {
                    if let Some(p) = self.out.classes[c.class].parent {
                        self.constructor_checks(p, n, callee.span);
                    }
                }
                None => {}
            }
            if self
                .fstack
                .last()
                .is_some_and(|f| matches!(f.kind, FuncKind::Lambda | FuncKind::Anonymous))
            {
                self.warn(ErrorCode::SuperNotAvailableParent, callee.span, vec![]);
            }
            return Type::Void;
        }
        let ct = match &callee.kind {
            ExprKind::Ident(name) => {
                // `fileRead` (or a host function with a file argument) called by name is fine.
                let b = self.lookup(name);
                if let Binding::System(s) = &b
                    && (s == "fileRead"
                        || matches!(self.host_function(s), FunctionLookup::Found(f) if f.file_argument))
                {
                    self.out.bindings.insert(NodeId::of(callee), b.clone());
                    let t = self.binding_type(&b);
                    self.set_type(callee, t.clone());
                    t
                } else {
                    self.expr(callee)
                }
            }
            ExprKind::Member { .. } => {
                self.method_callee = true;
                let t = self.expr(callee);
                self.method_callee = false;
                t
            }
            _ => self.expr(callee),
        };
        let arg_ts: Vec<Type> = args.iter().map(|a| self.expr(a)).collect();
        let binding = self.out.bindings.get(&NodeId::of(callee)).cloned();
        match (&callee.kind, binding) {
            (ExprKind::Ident(name), Some(Binding::Function(f))) => {
                let f = if self.v5() {
                    self.resolve_overload(name, f, &arg_ts, callee)
                } else {
                    f
                };
                self.purity_call(e.span, f);
                let info = self.out.funcs[f].clone();
                let ps = self.param_types(f);
                if n < info.min_args || n > info.max_args {
                    self.err(ErrorCode::InvalidParameterCount, callee.span, vec![]);
                    self.diag(
                        self.strict,
                        ErrorCode::InvalidParameterCount,
                        e.span,
                        vec![],
                    );
                    self.arity_incompatible(e.span, &arg_ts, &ps, self.strict);
                } else {
                    self.check_call_args(e.span, &arg_ts, &ps, false, args);
                    if self.v5() {
                        let pvs = self.out.funcs[f].params.clone();
                        for ((a, at), pv) in args.iter().zip(&arg_ts).zip(pvs) {
                            let target = self.enums.vars.get(&pv).copied();
                            let declared = self.out.vars[pv].declared.clone();
                            self.check_enum_store(target, declared.as_ref(), a, at);
                        }
                    }
                }
                // v5 generics: a return type `T` is the type of the argument bound to `T`.
                if let Some(g) = self.generic_fns.get(&f)
                    && let Some(r) = &g.ret
                    && let Some(t) = bind_type_var(r, &g.params, &arg_ts)
                {
                    return t;
                }
                // A call dispatched at run time has the return type of any of its overloads.
                if let Some(table) = self.out.overload_dispatch.get(&NodeId::of(callee)) {
                    let rets = table.iter().map(|(_, c)| self.out.funcs[*c].ret.clone());
                    return Type::union(rets.collect());
                }
                info.ret
            }
            (ExprKind::Ident(name), Some(Binding::System(_))) => {
                self.system_call(e, callee, name, &arg_ts, args)
            }
            (ExprKind::Ident(_), Some(Binding::Class(c))) => {
                // Oracle: arguments to a class without any constructor (inherited included).
                let no_ctor = self
                    .out
                    .class_chain(c)
                    .iter()
                    .all(|k| self.out.classes[*k].constructors.is_empty());
                if no_ctor && n > 0 && self.out.classes[c].builtin_parent.is_none() {
                    let cname = self.out.classes[c].name.clone();
                    self.err(ErrorCode::UnknownConstructor, callee.span, vec![cname]);
                    // Oracle: an error in strict mode, else a warning.
                    self.arity_incompatible(e.span, &arg_ts, &[], self.strict);
                }
                self.constructor_checks(c, n, callee.span);
                self.check_ctor_args(c, e.span, &arg_ts);
                Type::Instance(c)
            }
            (ExprKind::Ident(_), Some(Binding::BuiltinClass(b))) => {
                // v5 `new Array(n[, value])` (LeekScript 7872cfc).
                if self.v5() && b == "Array" && matches!(n, 1 | 2) {
                    return self.sized_array(args, &arg_ts);
                }
                // Oracle: the built-in classes have no constructor taking arguments, and these
                // none at all.
                let none = matches!(
                    b.as_str(),
                    "Function" | "Class" | "JSON" | "System" | "Value"
                );
                if none || n > 0 {
                    self.err(ErrorCode::UnknownConstructor, callee.span, vec![b.clone()]);
                }
                if n > 0 {
                    self.arity_incompatible(e.span, &arg_ts, &[], self.strict);
                }
                self.named_type(&b)
            }
            (ExprKind::Ident(name), Some(Binding::Method(c, _) | Binding::StaticMethod(c, _))) => {
                let is_static = self.class_ctx.is_some_and(|x| x.is_static);
                let mut ms = self.method_info(c, name, false);
                if is_static || ms.is_empty() {
                    ms.extend(self.method_info(c, name, true));
                }
                let all: Vec<(ClassId, MethodInfo)> = ms;
                if let Some((decl, m)) = all.iter().find(|(_, m)| m.min <= n && n <= m.max) {
                    if m.access == Access::Private && self.class_ctx.map(|x| x.class) != Some(*decl)
                    {
                        let dn = self.out.classes[*decl].name.clone();
                        let is_static = self.out.classes[*decl]
                            .static_methods
                            .iter()
                            .any(|x| x.func == m.func);
                        let code = if is_static {
                            ErrorCode::PrivateStaticMethod
                        } else {
                            ErrorCode::PrivateMethod
                        };
                        self.err(code, callee.span, vec![dn, name.clone()]);
                    }
                    self.out.funcs[m.func].ret.clone()
                } else {
                    let host = matches!(
                        self.host_function(name),
                        FunctionLookup::Found(f) if f.min() <= n && n <= f.max()
                    );
                    let sys = host
                        || stdlib::FUNCTIONS
                            .iter()
                            .any(|d| d.name == name && d.min_args <= n && n <= d.max_args);
                    if sys {
                        // Falls back to the system function (spec syntax §9.5 rule 18).
                        self.out
                            .bindings
                            .insert(NodeId::of(callee), Binding::System(name.clone()));
                        return self.system_call(e, callee, name, &arg_ts, args);
                    }
                    self.err(ErrorCode::InvalidParameterCount, callee.span, vec![]);
                    Type::Any
                }
            }
            (ExprKind::Member { object, name, .. }, _) => {
                if self.out.types.get(&NodeId::of(callee)) == Some(&Type::Null) {
                    self.not_callable(e, callee, &Type::Null, &arg_ts);
                }
                self.method_call(e, object, name, n, &arg_ts)
            }
            _ => {
                // Call through a value.
                let callable = |t: &Type| -> Option<bool> {
                    match t {
                        Type::Any => None,
                        Type::Function(_) | Type::ClassValue(_) => Some(true),
                        _ => Some(false),
                    }
                };
                let ms = ct.members();
                let flags: Vec<Option<bool>> = ms.iter().map(callable).collect();
                let all = flags.iter().all(|f| *f == Some(true));
                let none = flags.iter().all(|f| *f == Some(false));
                if self.strict && !all && !ct.is_any() {
                    let params = vec![self.text(callee.span), self.ty(&ct)];
                    self.warn(ErrorCode::MayNotBeCallable, callee.span, params);
                } else if none && !ct.is_any() {
                    self.not_callable(e, callee, &ct, &arg_ts);
                }
                // A nullable function value (a typed array's element) gives its return type
                // too (oracle bcc97d9: `t[0](c)` into a typed destination is not cast).
                let base = ct.without_null();
                match &base {
                    Type::Function(f) => {
                        if (n < f.min || n > f.max) && f.max != 0
                            || (f.max == 0 && f.min == 0 && n > 0 && !f.params.is_empty())
                            || f.min > n
                        {
                            self.diag(
                                self.strict,
                                ErrorCode::InvalidParameterCount,
                                e.span,
                                vec![],
                            );
                            let ps = f.params.clone();
                            self.arity_incompatible(e.span, &arg_ts, &ps, self.strict);
                        } else {
                            let ps = f.params.clone();
                            self.check_call_args(e.span, &arg_ts, &ps, false, args);
                        }
                        f.ret.clone()
                    }
                    Type::ClassValue(Some(ClassRef::User(c))) => Type::Instance(*c),
                    _ => Type::Any,
                }
            }
        }
    }

    /// v5 overload resolution (spec syntax §9.5 rule 19): the candidate of matching arity
    /// with the smallest argument distance; ties → `AMBIGUOUS_OVERLOAD`.
    fn resolve_overload(&mut self, name: &str, f: FuncId, args: &[Type], callee: &Expr) -> FuncId {
        let Some(cands) = self.overloads.get(name).cloned() else {
            return f;
        };
        if cands.len() < 2 {
            return f;
        }
        self.out.overload_dispatch.remove(&NodeId::of(callee));
        // v5 (LeekScript 6c8fa5b): an argument typed by a union of numbers chooses the
        // overload at run time, by the class of its value.
        if let Some(c) = self.overload_dispatch(&cands, args, callee) {
            return c;
        }
        let best = self.overload_distances(&cands, args);
        let Some(&(d0, c0)) = best.first() else {
            return f;
        };
        if best.len() > 1 && best[1].0 == d0 && d0 < 10000 {
            self.err(
                ErrorCode::AmbiguousOverload,
                callee.span,
                vec![name.to_string()],
            );
        }
        self.out
            .bindings
            .insert(NodeId::of(callee), Binding::Function(c0));
        if self.cur_func() != c0 {
            self.out.funcs[c0].uses += 1;
        }
        c0
    }

    /// The candidates applicable to `args`, by increasing distance (spec syntax §9.5 rule 19).
    fn overload_distances(&self, cands: &[FuncId], args: &[Type]) -> Vec<(usize, FuncId)> {
        let n = args.len();
        let mut best: Vec<(usize, FuncId)> = Vec::new();
        for &c in cands {
            let info = &self.out.funcs[c];
            if n < info.min_args || n > info.max_args {
                continue;
            }
            let ps = self.param_types(c);
            let d: usize = args
                .iter()
                .zip(&ps)
                .map(|(a, p)| match p.accepts(a, &self.out) {
                    Cast::Equals => 0,
                    Cast::Upcast => 1,
                    Cast::SafeDowncast => 100,
                    Cast::UnsafeDowncast => 1000,
                    Cast::Incompatible => 10000,
                })
                .sum();
            best.push((d, c));
        }
        best.sort_by_key(|x| x.0);
        best
    }

    /// v5 run-time overload choice (LeekScript 6c8fa5b): when arguments are typed by a union
    /// of numbers (`integer | real`, `integer | big_integer`…, without `null`), each
    /// combination of their member types picks its overload; different picks make the call
    /// dispatch on the values' classes (recorded in `overload_dispatch`). Not beyond 9
    /// combinations, nor when a combination has no unambiguous overload: the choice is then
    /// made statically. Returns the overload of the first combination when there is one
    /// choice for all of them, or when the call dispatches.
    fn overload_dispatch(
        &mut self,
        cands: &[FuncId],
        args: &[Type],
        callee: &Expr,
    ) -> Option<FuncId> {
        let unions: Vec<(usize, Vec<Type>)> = args
            .iter()
            .enumerate()
            .filter_map(|(i, a)| {
                let ms = match a {
                    Type::Union(ms) => ms.clone(),
                    _ => return None,
                };
                ms.iter()
                    .all(|m| matches!(m, Type::Int | Type::Real | Type::Big))
                    .then_some((i, ms))
            })
            .collect();
        if unions.is_empty() {
            return None;
        }
        let combinations: usize = unions.iter().map(|(_, ms)| ms.len()).product();
        if combinations > 9 {
            return None;
        }
        let mut table: Vec<crate::OverloadChoice> = Vec::new();
        for k in 0..combinations {
            let mut concrete = args.to_vec();
            let mut tested = vec![None; args.len()];
            let mut rest = k;
            for (i, ms) in &unions {
                let m = ms[rest % ms.len()].clone();
                rest /= ms.len();
                concrete[*i] = m.clone();
                tested[*i] = Some(m);
            }
            let best = self.overload_distances(cands, &concrete);
            let &(d0, c0) = best.first()?;
            if d0 >= 10000 || best.get(1).is_some_and(|b| b.0 == d0) {
                return None;
            }
            table.push((tested, c0));
        }
        let first = table[0].1;
        if table.iter().any(|(_, c)| *c != first) {
            for (_, c) in &table {
                if self.cur_func() != *c {
                    self.out.funcs[*c].uses += 1;
                }
            }
            self.out.overload_dispatch.insert(NodeId::of(callee), table);
        } else if self.cur_func() != first {
            self.out.funcs[first].uses += 1;
        }
        self.out
            .bindings
            .insert(NodeId::of(callee), Binding::Function(first));
        Some(first)
    }

    /// Declared parameter types of a function (`any` when untyped).
    fn param_types(&self, f: FuncId) -> Vec<Type> {
        self.out.funcs[f]
            .params
            .iter()
            .map(|&v| self.out.vars[v].declared.clone().unwrap_or(Type::Any))
            .collect()
    }

    /// Calling a value of a type that is never callable: `NOT_CALLABLE` on the callee and the
    /// call-level `INCOMPATIBLE_TYPE` (no parameters) (oracle).
    fn not_callable(&mut self, e: &Expr, callee: &Expr, t: &Type, args: &[Type]) {
        let params = vec![self.text(callee.span), self.ty(t)];
        self.warn(ErrorCode::NotCallable, callee.span, params);
        self.arity_incompatible(e.span, args, &[], false);
    }

    /// v5 `new Array(n[, value])`: the size must be an integer (`WRONG_ARGUMENT_TYPE`, in
    /// strict mode `DANGEROUS_CONVERSION` for a narrowing); the array has the value's type as
    /// element type (`null` without a value).
    fn sized_array(&mut self, args: &[Expr], arg_ts: &[Type]) -> Type {
        let (size, st) = (&args[0], &arg_ts[0]);
        match Type::Int.accepts(st, &self.out) {
            Cast::Incompatible => {
                let ps = vec![
                    "1".to_string(),
                    self.text(size.span),
                    self.ty(st),
                    "integer".to_string(),
                ];
                self.diag(self.strict, ErrorCode::WrongArgumentType, size.span, ps);
            }
            Cast::SafeDowncast | Cast::UnsafeDowncast if self.strict => {
                let ps = vec![format!("({})", self.ty(st)), "(integer)".to_string()];
                self.warn(ErrorCode::DangerousConversion, size.span, ps);
            }
            _ => {}
        }
        let element = arg_ts.get(1).cloned().unwrap_or(Type::Null);
        Type::Array(Box::new(element))
    }

    /// The call-level `INCOMPATIBLE_TYPE` of a call with the wrong number of arguments
    /// (oracle: reported with `INVALID_PARAMETER_COUNT`, error when `error`).
    fn arity_incompatible(&mut self, span: Span, args: &[Type], params: &[Type], error: bool) {
        let at: Vec<String> = args.iter().map(|t| self.ty(t)).collect();
        let pt: Vec<String> = params.iter().map(|t| self.ty(t)).collect();
        let ps = vec![
            format!("({})", at.join(", ")),
            format!("({})", pt.join(", ")),
        ];
        self.diag(error, ErrorCode::IncompatibleType, span, ps);
    }

    /// Generic argument check of a call (spec syntax §9.5 rule 24): `WRONG_ARGUMENT_TYPE` on
    /// each incompatible argument (when the argument expressions `exprs` are given), then one
    /// call-level diagnostic.
    fn check_call_args(
        &mut self,
        span: Span,
        args: &[Type],
        params: &[Type],
        method: bool,
        exprs: &[Expr],
    ) {
        let mut worst = Cast::Equals;
        for (i, (a, p)) in args.iter().zip(params).enumerate() {
            if p.is_any() {
                continue;
            }
            let c = p.accepts(a, &self.out);
            worst = worst.max(c);
            // Oracle: containers of incompatible elements only fail at the call level.
            if c == Cast::Incompatible
                && erase_elements(p).accepts(&erase_elements(a), &self.out) == Cast::Incompatible
                && let Some(x) = exprs.get(i)
            {
                let ps = vec![
                    (i + 1).to_string(),
                    self.text(x.span),
                    self.ty(a),
                    self.ty(p),
                ];
                self.diag(self.strict, ErrorCode::WrongArgumentType, x.span, ps);
            }
        }
        if worst <= Cast::Upcast || !(worst == Cast::Incompatible || self.strict) {
            return;
        }
        let at: Vec<String> = args.iter().map(|t| self.ty(t)).collect();
        let pt: Vec<String> = params.iter().take(args.len()).map(|t| self.ty(t)).collect();
        let ps = vec![
            format!("({})", at.join(", ")),
            format!("({})", pt.join(", ")),
        ];
        if worst == Cast::Incompatible {
            self.diag(method || self.strict, ErrorCode::IncompatibleType, span, ps);
        } else {
            self.warn(ErrorCode::DangerousConversion, span, ps);
        }
    }

    /// Argument check against the constructor selected for `n` arguments.
    fn check_ctor_args(&mut self, c: ClassId, span: Span, args: &[Type]) {
        let n = args.len();
        for k in self.out.class_chain(c) {
            let ctors = self.out.classes[k].constructors.clone();
            if let Some(m) = ctors.iter().find(|m| m.min <= n && n <= m.max) {
                let ps = self.param_types(m.func);
                // Oracle (bcc97d9): an incompatible constructor argument is an error in strict
                // mode only (a warning otherwise; the call is checked at run time).
                self.check_call_args(span, args, &ps, false, &[]);
                return;
            }
            if !ctors.is_empty() {
                return;
            }
        }
    }

    /// A file path argument (`fileRead`, host functions with a file argument): a string
    /// literal names a file read at compile time (this run has none: `FILE_NOT_FOUND`); a
    /// path computed at run time is read then (oracle bcc97d9), unless its type cannot be a
    /// string (`FILE_PATH_EXPECTED`). Reported at the argument (at the callee without one).
    fn file_argument(&mut self, callee: &Expr, args: &[Expr], arg_ts: &[Type]) {
        let span = args.first().map_or(callee.span, |a| a.span);
        let code = match (args.first(), arg_ts.first()) {
            (Some(a), _) if let ExprKind::String(lit) = &a.kind => {
                // Resolved like an include, relative to the calling file, and replaced by
                // the file's text (Java `inlineFileArgument`).
                let found = self
                    .files
                    .as_mut()
                    .and_then(|f| f(a.span.start, &lit.value));
                match found {
                    Some(crate::FileArg::Found(text)) => {
                        self.out.file_args.insert(NodeId::of(a), text);
                        return;
                    }
                    Some(crate::FileArg::TooLarge) => {
                        self.err(ErrorCode::FileTooLarge, a.span, vec![lit.value.clone()]);
                        return;
                    }
                    None => {
                        self.err(ErrorCode::FileNotFound, a.span, vec![lit.value.clone()]);
                        return;
                    }
                }
            }
            (Some(_), Some(t))
                if Type::Str.nullable().accepts(t, &self.out) != Cast::Incompatible =>
            {
                return;
            }
            _ => ErrorCode::FilePathExpected,
        };
        self.err(code, span, vec![]);
    }
    fn system_call(
        &mut self,
        e: &Expr,
        callee: &Expr,
        name: &str,
        arg_ts: &[Type],
        args: &[Expr],
    ) -> Type {
        let n = arg_ts.len();
        self.purity_system_call(e.span, name, name, args.first());
        match self.host_function(name) {
            FunctionLookup::Found(f) => {
                // Same rules as library functions (legacy spec §1.6 for v1–2).
                let (min, max) = (f.min(), f.max());
                let ret = host_type(&f.ret);
                if (n < min || n > max) && self.version < 3 {
                    self.warn(ErrorCode::InvalidParameterCount, e.span, vec![]);
                    return ret;
                }
                if n < min || n > max {
                    self.err(ErrorCode::InvalidParameterCount, callee.span, vec![]);
                    self.diag(
                        self.strict,
                        ErrorCode::InvalidParameterCount,
                        e.span,
                        vec![],
                    );
                    return Type::Any;
                }
                if f.file_argument {
                    // Like `fileRead`: the path must be a literal, replaced by the file's text
                    // at compile time.
                    self.file_argument(callee, args, arg_ts);
                }
                let params: Vec<Type> = f.params.iter().map(|p| host_type(&p.ty)).collect();
                self.check_arg_types(e.span, &params, Some(&params), arg_ts, args);
                return ret;
            }
            FunctionLookup::NotAvailable { since } => {
                self.err(
                    ErrorCode::FunctionNotAvailable,
                    callee.span,
                    vec![since.to_string(), self.version.to_string()],
                );
                return Type::Any;
            }
            FunctionLookup::Removed { until, replacement } => {
                match replacement {
                    Some(r) => self.err(
                        ErrorCode::RemovedFunctionReplacement,
                        callee.span,
                        vec![until.to_string(), self.version.to_string(), r.to_string()],
                    ),
                    None => self.err(
                        ErrorCode::RemovedFunction,
                        callee.span,
                        vec![until.to_string(), self.version.to_string()],
                    ),
                }
                return Type::Any;
            }
            FunctionLookup::Unknown => {}
        }
        match stdlib::lookup(name, self.version as u8) {
            Lookup::Found(def) => {
                // Oracle: a wrong arity is also a call-level INCOMPATIBLE_TYPE, the function's
                // parameters displayed when it has a single signature.
                let shown = {
                    let all = signatures::signatures(name);
                    if all.len() == 1 {
                        all[0].params.clone()
                    } else {
                        Vec::new()
                    }
                };
                // Legacy spec §1.6: v1–2 only warn and run the call (missing arguments are
                // null, extra ones ignored).
                if (n < def.min_args || n > def.max_args) && self.version < 3 {
                    self.warn(ErrorCode::InvalidParameterCount, e.span, vec![]);
                    self.arity_incompatible(e.span, arg_ts, &shown, false);
                    return signatures::return_type(name, arg_ts);
                }
                if n < def.min_args || n > def.max_args {
                    self.err(ErrorCode::InvalidParameterCount, callee.span, vec![]);
                    self.diag(
                        self.strict,
                        ErrorCode::InvalidParameterCount,
                        e.span,
                        vec![],
                    );
                    self.arity_incompatible(e.span, arg_ts, &shown, self.strict);
                    return Type::Any;
                }
                if name == "fileRead" {
                    self.file_argument(callee, args, arg_ts);
                }
                self.check_system_args(e.span, name, arg_ts, args);
                signatures::return_type(name, arg_ts)
            }
            Lookup::NotAvailable => {
                let def = stdlib::FUNCTIONS.iter().find(|d| d.name == name);
                let min = def.map_or(1, |d| d.since);
                self.err(
                    ErrorCode::FunctionNotAvailable,
                    callee.span,
                    vec![min.to_string(), self.version.to_string()],
                );
                Type::Any
            }
            Lookup::Removed { replacement } => {
                let def = stdlib::FUNCTIONS.iter().find(|d| d.name == name);
                let max = def.and_then(|d| d.until).map_or(4, |u| u.0);
                match replacement {
                    Some(r) => self.err(
                        ErrorCode::RemovedFunctionReplacement,
                        callee.span,
                        vec![max.to_string(), self.version.to_string(), r],
                    ),
                    None => self.err(
                        ErrorCode::RemovedFunction,
                        callee.span,
                        vec![max.to_string(), self.version.to_string()],
                    ),
                }
                Type::Any
            }
            Lookup::Unknown => Type::Any,
        }
    }

    fn check_system_args(&mut self, span: Span, name: &str, arg_ts: &[Type], args: &[Expr]) {
        let all = signatures::signatures(name);
        let single = (all.len() == 1).then(|| all[0].params.clone());
        let sigs: Vec<signatures::Sig> = all
            .into_iter()
            .filter(|s| s.params.len() == arg_ts.len())
            .collect();
        if sigs.is_empty() {
            return;
        }
        let cost = |c: Cast| match c {
            Cast::Equals => 0,
            Cast::Upcast => 1,
            Cast::SafeDowncast => 100,
            Cast::UnsafeDowncast => 1000,
            Cast::Incompatible => 10000,
        };
        let mut best: Option<(usize, usize)> = None;
        for (i, s) in sigs.iter().enumerate() {
            let d: usize = s
                .params
                .iter()
                .zip(arg_ts)
                .map(|(p, a)| cost(p.accepts(a, &self.out)))
                .sum::<usize>()
                .min(1000);
            if best.is_none_or(|(_, bd)| d < bd) {
                best = Some((i, d));
            }
        }
        let Some((bi, _)) = best else { return };
        let s = sigs[bi].clone();
        self.check_arg_types(span, &s.params, single.as_deref(), arg_ts, args);
    }

    /// Argument compatibility diagnostics of a system or host call (spec syntax §9.5 rule 24):
    /// `WRONG_ARGUMENT_TYPE` on each incompatible argument (against the selected signature
    /// `params`), then one call-level `INCOMPATIBLE_TYPE` (or, in strict mode, for a downcast,
    /// `DANGEROUS_CONVERSION`) over the whole call, the function's parameters displayed only
    /// when it has a single signature (`shown`).
    fn check_arg_types(
        &mut self,
        span: Span,
        params: &[Type],
        shown: Option<&[Type]>,
        arg_ts: &[Type],
        args: &[Expr],
    ) {
        let mut worst = Cast::Equals;
        for (i, (p, a)) in params.iter().zip(arg_ts).enumerate() {
            let c = p.accepts(a, &self.out);
            worst = worst.max(c);
            if c == Cast::Incompatible
                && erase_elements(p).accepts(&erase_elements(a), &self.out) == Cast::Incompatible
            {
                let params = vec![
                    (i + 1).to_string(),
                    self.text(args[i].span),
                    self.ty(a),
                    self.ty(p),
                ];
                self.diag(
                    self.strict,
                    ErrorCode::WrongArgumentType,
                    args[i].span,
                    params,
                );
            }
        }
        if worst <= Cast::Upcast || !(worst == Cast::Incompatible || self.strict) {
            return;
        }
        let at: Vec<String> = arg_ts.iter().map(|t| self.ty(t)).collect();
        let pt: Vec<String> = shown.unwrap_or(&[]).iter().map(|t| self.ty(t)).collect();
        let ps = vec![
            format!("({})", at.join(", ")),
            format!("({})", pt.join(", ")),
        ];
        if worst == Cast::Incompatible {
            self.diag(self.strict, ErrorCode::IncompatibleType, span, ps);
        } else {
            self.warn(ErrorCode::DangerousConversion, span, ps);
        }
    }

    fn method_call(
        &mut self,
        e: &Expr,
        object: &Expr,
        name: &Ident,
        n: usize,
        arg_ts: &[Type],
    ) -> Type {
        let ot = self
            .out
            .types
            .get(&NodeId::of(object))
            .cloned()
            .unwrap_or(Type::Any);
        let member = name.name.as_str();
        if self.v5() {
            if let Some(c) = self.enum_class_value(object)
                && let Some(t) = self.enum_static_call(c, member, n, name.span)
            {
                return t;
            }
            if let Some(c) = self.enum_of(object)
                && let Some(t) = self.enum_instance_call(c, member, n, name.span)
            {
                self.out.enum_exprs.insert(NodeId::of(object), c);
                if let Some((_, m)) = self
                    .method_info(c, member, false)
                    .into_iter()
                    .find(|(_, m)| m.min <= n && n <= m.max)
                {
                    let ps = self.param_types(m.func);
                    self.check_call_args(e.span, arg_ts, &ps, true, &[]);
                }
                return t;
            }
        }
        match (&object.kind, &ot) {
            (ExprKind::Super, _) => {
                let Some(ctx) = self.class_ctx else {
                    return Type::Any;
                };
                let Some(p) = self.out.classes[ctx.class].parent else {
                    return Type::Any;
                };
                let ms = self.method_info(p, member, ctx.is_static);
                if let Some((_, m)) = ms.iter().find(|(_, m)| m.min <= n && n <= m.max) {
                    return self.out.funcs[m.func].ret.clone();
                }
                if ms.is_empty() && n == 0 && (member == "keys" || member == "values") {
                    return Type::any_array();
                }
                if ms.is_empty() {
                    let pn = self.out.classes[p].name.clone();
                    self.err(
                        ErrorCode::UnknownMethod,
                        name.span,
                        vec![pn, member.to_string()],
                    );
                } else {
                    self.err(ErrorCode::InvalidParameterCount, name.span, vec![]);
                }
                Type::Any
            }
            (_, Type::Instance(c)) => {
                let c = *c;
                let ms = self.method_info(c, member, false);
                if let Some((decl, m)) = ms.iter().find(|(_, m)| m.min <= n && n <= m.max) {
                    let from = self.class_ctx.map(|x| x.class);
                    let denied = match m.access {
                        Access::Public => false,
                        Access::Private => from != Some(*decl),
                        Access::Protected => !from.is_some_and(|f| {
                            self.out.class_chain(f).contains(decl)
                                || self.out.class_chain(*decl).contains(&f)
                        }),
                    };
                    if denied {
                        let dn = self.out.classes[*decl].name.clone();
                        let code = if m.access == Access::Private {
                            ErrorCode::PrivateMethod
                        } else {
                            ErrorCode::ProtectedMethod
                        };
                        self.err(code, name.span, vec![dn, member.to_string()]);
                    }
                    let ps = self.param_types(m.func);
                    self.check_call_args(e.span, arg_ts, &ps, true, &[]);
                    return self.out.funcs[m.func].ret.clone();
                }
                if !ms.is_empty() {
                    self.err(ErrorCode::InvalidParameterCount, e.span, vec![]);
                }
                Type::Any
            }
            (_, Type::ClassValue(Some(ClassRef::User(c)))) => {
                let c = *c;
                let ms = self.method_info(c, member, true);
                if let Some((decl, m)) = ms.iter().find(|(_, m)| m.min <= n && n <= m.max) {
                    let from = self.class_ctx.map(|x| x.class);
                    let denied = match m.access {
                        Access::Public => false,
                        Access::Private => from != Some(c),
                        Access::Protected => !from.is_some_and(|f| {
                            self.out.class_chain(f).contains(decl)
                                || self.out.class_chain(*decl).contains(&f)
                        }),
                    };
                    if denied {
                        let cn = self.out.classes[c].name.clone();
                        let code = if m.access == Access::Private {
                            ErrorCode::PrivateStaticMethod
                        } else {
                            ErrorCode::ProtectedStaticMethod
                        };
                        self.err(code, name.span, vec![cn, member.to_string()]);
                    }
                    let ps = self.param_types(m.func);
                    self.check_call_args(e.span, arg_ts, &ps, false, &[]);
                    return self.out.funcs[m.func].ret.clone();
                }
                if !ms.is_empty() {
                    self.err(ErrorCode::InvalidParameterCount, e.span, vec![]);
                }
                Type::Any
            }
            (_, Type::Array(_) | Type::Map(..) | Type::Set(_)) if self.v5() => {
                // v5 method form of a library function on a typed container.
                let receiver = match ot {
                    Type::Array(_) => stdlib::Receiver::Array,
                    Type::Map(..) => stdlib::Receiver::Map,
                    _ => stdlib::Receiver::Set,
                };
                if let Some(def) = stdlib::lookup_method(receiver, member, self.version as u8) {
                    self.purity_system_call(e.span, def.name, member, Some(object));
                }
                Type::Any
            }
            (_, Type::ClassValue(_)) if self.v5() => {
                // Namespace call `Math.sqrt(x)`, `Array.push(a, x)`.
                if let ExprKind::Ident(class) = &object.kind
                    && let Some(def) = stdlib::lookup_static(class, member, self.version as u8)
                    && (n < def.min_args || n > def.max_args)
                {
                    self.err(ErrorCode::InvalidParameterCount, name.span, vec![]);
                }
                Type::Any
            }
            _ => Type::Any,
        }
    }
}

/// Statements at top level (including v5 `export` declarations).
fn top_level(stmts: &[Stmt]) -> Vec<&Stmt> {
    let mut out = Vec::new();
    for s in stmts {
        match &s.kind {
            StmtKind::Export(ExportDecl::Decl(inner)) => out.push(&**inner),
            _ => out.push(s),
        }
    }
    out
}

/// (min, max) argument counts of a parameter list.
pub(crate) fn arity(params: &[Param]) -> (usize, usize) {
    let min = params.iter().filter(|p| p.default.is_none()).count();
    (min, params.len())
}

fn strip_non_null(e: &Expr) -> &Expr {
    match &e.kind {
        ExprKind::Postfix {
            op: PostfixOp::NonNull,
            operand,
            ..
        } => strip_non_null(operand),
        ExprKind::Paren(inner) => strip_non_null(inner),
        _ => e,
    }
}

/// Whether an interval bound is infinite (absent, `∞`, `-∞`, an overflowing literal).
fn infinite_bound(b: Option<&Expr>, _upper: bool) -> bool {
    match b {
        None => true,
        Some(e) => match &e.kind {
            ExprKind::Number(n) => match n.value {
                NumberValue::Real(r) => r.is_infinite(),
                _ => false,
            },
            ExprKind::Paren(inner) => infinite_bound(Some(inner), _upper),
            _ => false,
        },
    }
}

/// Key and value types of the elements of an iterable type.
fn element_types(t: &Type) -> (Type, Type) {
    match t {
        Type::Array(e) => (
            Type::Int,
            if **e == Type::Empty {
                Type::Any
            } else {
                (**e).clone()
            },
        ),
        Type::Map(k, v) => (
            if **k == Type::Empty {
                Type::Any
            } else {
                (**k).clone()
            },
            if **v == Type::Empty {
                Type::Any
            } else {
                (**v).clone()
            },
        ),
        Type::Set(e) => (
            Type::Int,
            if **e == Type::Empty {
                Type::Any
            } else {
                (**e).clone()
            },
        ),
        Type::Interval(e) => (
            Type::Int,
            match **e {
                Type::Int => Type::Int,
                Type::Real => Type::Real,
                _ => Type::Any,
            },
        ),
        _ => (Type::Any, Type::Any),
    }
}

/// A type with the element types of its containers forgotten (unions member-wise).
fn erase_elements(t: &Type) -> Type {
    match t {
        Type::Array(_) => Type::any_array(),
        Type::Set(_) => Type::Set(Box::new(Type::Any)),
        Type::Map(..) => Type::any_map(),
        Type::Union(ms) => Type::union(ms.iter().map(erase_elements).collect()),
        t => t.clone(),
    }
}

/// Narrowings: (key, type) pairs ([`Analyzer::narrow_key`]).
type Narrowings = Vec<(String, Type)>;

/// Whether forgetting key `forgotten` forgets key `k` (itself, its fields, its entries).
fn covers(forgotten: &str, k: &str) -> bool {
    if let Some(base) = forgotten.strip_suffix('[') {
        return k.starts_with(base) && k[base.len()..].starts_with('[');
    }
    k == forgotten
        || k.strip_prefix(forgotten)
            .is_some_and(|r| r.starts_with('.') || r.starts_with('['))
}

/// `t` without the members `g` accepts as they are (`None`: nothing removed, or nothing
/// left).
fn subtract(t: &Type, g: &Type, h: &dyn crate::types::Hierarchy) -> Option<Type> {
    if t.is_any() {
        return None;
    }
    let ms = t.members();
    let rest: Vec<Type> = ms
        .iter()
        .filter(|m| !matches!(g.accepts(m, h), Cast::Equals | Cast::Upcast))
        .cloned()
        .collect();
    (!rest.is_empty() && rest.len() < ms.len()).then(|| Type::union(rest))
}

/// Whether a loop body has a `break` of its own (not of a nested loop or switch).
fn body_breaks(b: &Body) -> bool {
    match b {
        Body::Block(b) => b.statements.iter().any(stmt_breaks),
        Body::Single(s) => stmt_breaks(s),
        Body::Empty(_) => false,
    }
}

fn stmt_breaks(s: &Stmt) -> bool {
    match &s.kind {
        StmtKind::Break => true,
        StmtKind::Block(b) => b.statements.iter().any(stmt_breaks),
        StmtKind::If(i) => if_breaks(i),
        _ => false,
    }
}

fn if_breaks(i: &IfStmt) -> bool {
    body_breaks(&i.then_body)
        || i.else_branch.as_ref().is_some_and(|e| match &e.kind {
            ElseKind::If(inner) => if_breaks(inner),
            ElseKind::Else(b) => body_breaks(b),
        })
}

/// Whether a body always leaves the enclosing block (`return`, `break`, `continue`, `throw`
/// as its last statement).
fn body_exits(b: &Body) -> bool {
    let last = match b {
        Body::Block(block) => block.statements.last(),
        Body::Single(s) => Some(&**s),
        Body::Empty(_) => None,
    };
    last.is_some_and(|s| {
        matches!(
            s.kind,
            StmtKind::Return(_) | StmtKind::Break | StmtKind::Continue
        )
    })
}

/// Static type of `c[k]` (spec syntax §9.9).
fn index_result(t: &Type, strict: bool) -> Type {
    match t {
        Type::Array(e) => {
            let e = if **e == Type::Empty {
                Type::Any
            } else {
                (**e).clone()
            };
            if strict || e.is_any() {
                e
            } else {
                e.nullable()
            }
        }
        Type::Map(_, v) => {
            // Oracle: an entry of an empty map literal reads as `null`.
            if **v == Type::Empty {
                return Type::Null;
            }
            let v = (**v).clone();
            if v.is_any() { v } else { v.nullable() }
        }
        Type::Str => Type::Str,
        _ => Type::Any,
    }
}

/// Direct sub-expressions of an expression (lambda and function bodies excluded).
fn sub_exprs(e: &Expr) -> Vec<&Expr> {
    match &e.kind {
        ExprKind::Template(parts) => parts
            .iter()
            .filter_map(|p| match p {
                TemplatePart::Expr(x) => Some(x),
                TemplatePart::Text(..) => None,
            })
            .collect(),
        ExprKind::Array(xs) => xs.iter().collect(),
        ExprKind::Map(es) => es.iter().flat_map(|m| [&m.key, &m.value]).collect(),
        ExprKind::Set(items) => items
            .iter()
            .flat_map(|i| match i {
                SetItem::Value(x) => vec![x],
                SetItem::Range(a, b) => vec![a, b],
            })
            .collect(),
        ExprKind::Interval(i) => i.lower.iter().chain(i.upper.iter()).map(|b| &**b).collect(),
        ExprKind::Object(fs) => fs.iter().map(|f| &f.value).collect(),
        ExprKind::Paren(x) => vec![x],
        ExprKind::Unary { operand, .. } | ExprKind::Postfix { operand, .. } => vec![operand],
        ExprKind::Binary { left, right, .. } => vec![left, right],
        ExprKind::Ternary {
            cond,
            then,
            otherwise,
        } => vec![cond, then, otherwise],
        ExprKind::Cast { expr, .. } => vec![expr],
        ExprKind::Call { callee, args } => {
            let mut v: Vec<&Expr> = vec![callee];
            v.extend(args.iter());
            v
        }
        ExprKind::Index { target, index, .. } => vec![target, index],
        ExprKind::Slice {
            target,
            start,
            end,
            step,
            ..
        } => {
            let mut v: Vec<&Expr> = vec![target];
            v.extend(
                start
                    .iter()
                    .chain(end.iter())
                    .chain(step.iter())
                    .map(|b| &**b),
            );
            v
        }
        ExprKind::Member { object, .. } => vec![object],
        ExprKind::Match(m) => {
            let mut v: Vec<&Expr> = vec![&m.subject];
            for a in &m.arms {
                if let Some(ps) = &a.patterns {
                    v.extend(ps.iter());
                }
                v.push(&a.value);
            }
            v
        }
        _ => Vec::new(),
    }
}

/// Names assigned with a plain `name = …` anywhere in the program, function bodies
/// included (legacy spec §1.5.4).
fn collect_function_assignments(stmts: &[Stmt], out: &mut Vec<String>) {
    for s in stmts {
        if let StmtKind::Function(f) = &s.kind {
            collect_function_assignments(&f.body.statements, out);
        }
    }
    let mut nested: Vec<&Expr> = Vec::new();
    visit_stmts(stmts, &mut |e, _| match &e.kind {
        ExprKind::Binary {
            op: BinaryOp::Assign,
            left,
            ..
        } => {
            let mut l = &**left;
            while let ExprKind::Paren(x) = &l.kind {
                l = x;
            }
            if let ExprKind::Ident(n) = &l.kind {
                out.push(n.clone());
            }
        }
        ExprKind::Function(_) | ExprKind::Lambda(_) => nested.push(e),
        _ => {}
    });
    for e in nested {
        match &e.kind {
            ExprKind::Function(f) => collect_function_assignments(&f.body.statements, out),
            ExprKind::Lambda(l) => match &l.body {
                LambdaBody::Block(b) => collect_function_assignments(&b.statements, out),
                LambdaBody::Expr(x) => {
                    let st = Stmt {
                        kind: StmtKind::Expr((**x).clone()),
                        span: x.span,
                    };
                    collect_function_assignments(std::slice::from_ref(&st), out);
                }
            },
            _ => {}
        }
    }
}

/// Visits every expression of a statement list; `tail` tells whether the expression is
/// the direct value of a (non-optional) `return`.
fn visit_stmts<'a>(stmts: &'a [Stmt], f: &mut dyn FnMut(&'a Expr, bool)) {
    for s in stmts {
        visit_stmt(s, f);
    }
}

fn visit_body<'a>(b: &'a Body, f: &mut dyn FnMut(&'a Expr, bool)) {
    match b {
        Body::Block(b) => visit_stmts(&b.statements, f),
        Body::Single(s) => visit_stmt(s, f),
        Body::Empty(_) => {}
    }
}

fn visit_expr<'a>(e: &'a Expr, tail: bool, f: &mut dyn FnMut(&'a Expr, bool)) {
    f(e, tail);
    match &e.kind {
        // Tail position extends into parentheses, ternary branches and the right operand
        // of `&&` / `||`.
        ExprKind::Paren(x) => visit_expr(x, tail, f),
        ExprKind::Ternary {
            cond,
            then,
            otherwise,
        } => {
            visit_expr(cond, false, f);
            visit_expr(then, tail, f);
            visit_expr(otherwise, tail, f);
        }
        ExprKind::Binary {
            op: BinaryOp::And | BinaryOp::Or,
            left,
            right,
            ..
        } => {
            visit_expr(left, false, f);
            visit_expr(right, tail, f);
        }
        _ => {
            for x in sub_exprs(e) {
                visit_expr(x, false, f);
            }
        }
    }
}

fn visit_stmt<'a>(s: &'a Stmt, f: &mut dyn FnMut(&'a Expr, bool)) {
    match &s.kind {
        StmtKind::Expr(e) => visit_expr(e, false, f),
        StmtKind::Var(v) => v
            .items
            .iter()
            .filter_map(|i| i.init.as_ref())
            .for_each(|e| visit_expr(e, false, f)),
        StmtKind::Global(g) => g
            .items
            .iter()
            .filter_map(|i| i.init.as_ref())
            .for_each(|e| visit_expr(e, false, f)),
        StmtKind::Return(r) => {
            if let Some(e) = &r.value {
                let mut inner = e;
                while let ExprKind::Paren(x) = &inner.kind {
                    inner = x;
                }
                visit_expr(inner, !r.optional, f);
            }
        }
        StmtKind::If(i) => visit_if(i, f),
        StmtKind::While(w) => {
            visit_expr(&w.cond, false, f);
            visit_body(&w.body, f);
        }
        StmtKind::DoWhile(d) => {
            visit_body(&d.body, f);
            visit_expr(&d.cond, false, f);
        }
        StmtKind::For(x) => {
            visit_expr(&x.init, false, f);
            visit_expr(&x.cond, false, f);
            visit_expr(&x.incr, false, f);
            visit_body(&x.body, f);
        }
        StmtKind::ForIn(x) => {
            visit_expr(&x.iterable, false, f);
            visit_body(&x.body, f);
        }
        StmtKind::ForIt(x) => {
            visit_expr(&x.iterable, false, f);
            visit_body(&x.body, f);
        }
        StmtKind::Switch(sw) => {
            visit_expr(&sw.subject, false, f);
            for c in &sw.clauses {
                for l in &c.labels {
                    if let SwitchLabel::Case(e) = l {
                        visit_expr(e, false, f);
                    }
                }
                visit_stmts(&c.body, f);
            }
        }
        StmtKind::Block(b) => visit_stmts(&b.statements, f),
        _ => {}
    }
}

fn visit_if<'a>(i: &'a IfStmt, f: &mut dyn FnMut(&'a Expr, bool)) {
    visit_expr(&i.cond, false, f);
    visit_body(&i.then_body, f);
    if let Some(e) = &i.else_branch {
        match &e.kind {
            ElseKind::If(inner) => visit_if(inner, f),
            ElseKind::Else(b) => visit_body(b, f),
        }
    }
}

/// Kinds of [`Analyzer::name_spans`] keys.
const NAME_VAR: u8 = 0;
const NAME_GLOBAL: u8 = 1;
const NAME_FUNC: u8 = 2;

/// Library functions reading a map without removing a key (their first argument keeps the
/// map's entries, oracle).
const MAP_READERS: &[&str] = &[
    "mapContainsKey",
    "mapContains",
    "mapGet",
    "mapSize",
    "mapIsEmpty",
    "mapKeys",
    "mapKeySet",
    "mapValues",
    "mapSearch",
    "mapMin",
    "mapMax",
    "mapSum",
    "mapAverage",
    "count",
];

/// Whole-program facts deciding whether `mapContainsKey(m, k)` makes `m[k]` present, by
/// variable *name* (a name shared by several variables accumulates their facts, which only
/// disables narrowings): a map or key variable must never be reassigned, a map's every use
/// must keep its entries (`m[k]`, iteration, a [`MAP_READERS`] function), and the entry takes
/// the value type only when the map was initialised by a literal of non-null values and never
/// had a possibly-null value written.
#[derive(Debug, Default)]
pub(crate) struct EntryFacts {
    reassigned: HashSet<String>,
    uses: HashMap<String, usize>,
    preserving: HashMap<String, usize>,
    null_free_init: HashSet<String>,
    cells_may_be_null: HashSet<String>,
}

impl EntryFacts {
    pub(crate) fn scan(stmts: &[Stmt]) -> Self {
        let mut f = EntryFacts::default();
        f.stmts(stmts);
        f
    }

    /// `name` designates the same map at every `mapContainsKey` and read.
    pub(crate) fn stable_map(&self, name: &str) -> bool {
        !self.reassigned.contains(name)
            && self.uses.get(name).copied().unwrap_or(0)
                <= self.preserving.get(name).copied().unwrap_or(0)
    }

    /// `name` is never reassigned.
    pub(crate) fn stable(&self, name: &str) -> bool {
        !self.reassigned.contains(name)
    }

    /// The entries of map `name` never hold null.
    pub(crate) fn null_free(&self, name: &str) -> bool {
        self.null_free_init.contains(name) && !self.cells_may_be_null.contains(name)
    }

    fn preserve(&mut self, e: &Expr) {
        if let ExprKind::Ident(n) = &strip_parens(e).kind {
            *self.preserving.entry(n.clone()).or_default() += 1;
        }
    }

    fn reassign(&mut self, e: &Expr) {
        let e = strip_non_null(e);
        if let ExprKind::Ident(n) = &strip_parens(e).kind {
            self.reassigned.insert(n.clone());
            *self.preserving.entry(n.clone()).or_default() += 1;
        }
    }

    fn stmts(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            self.stmt(s);
        }
    }

    fn body(&mut self, b: &Body) {
        match b {
            Body::Block(b) => self.stmts(&b.statements),
            Body::Single(s) => self.stmt(s),
            Body::Empty(_) => {}
        }
    }

    fn binding(&mut self, b: &ForBinding) {
        if matches!(b.decl, ForDecl::None) {
            self.reassigned.insert(b.name.name.clone());
        }
    }

    fn items(&mut self, items: &[VarItem]) {
        for i in items {
            if let Some(init) = &i.init {
                if let ExprKind::Map(entries) = &strip_parens(init).kind
                    && entries.iter().all(|m| null_free(&m.value))
                {
                    self.null_free_init.insert(i.name.name.clone());
                }
                self.expr(init);
            }
        }
    }

    fn params(&mut self, ps: &[Param]) {
        for p in ps {
            if let Some(d) = &p.default {
                self.expr(d);
            }
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        match &s.kind {
            StmtKind::Expr(e) => self.expr(e),
            StmtKind::Var(v) => self.items(&v.items),
            StmtKind::Global(g) => self.items(&g.items),
            StmtKind::Return(r) => {
                if let Some(e) = &r.value {
                    self.expr(e);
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
            StmtKind::For(x) => {
                self.binding(&x.binding);
                self.expr(&x.init);
                self.expr(&x.cond);
                self.expr(&x.incr);
                self.body(&x.body);
            }
            StmtKind::ForIn(x) => {
                if let Some(k) = &x.key {
                    self.binding(k);
                }
                self.binding(&x.value);
                self.preserve(&x.iterable);
                self.expr(&x.iterable);
                self.body(&x.body);
            }
            StmtKind::ForIt(x) => {
                self.preserve(&x.iterable);
                self.expr(&x.iterable);
                self.body(&x.body);
            }
            StmtKind::Switch(sw) => {
                self.expr(&sw.subject);
                for c in &sw.clauses {
                    for l in &c.labels {
                        if let SwitchLabel::Case(e) = l {
                            self.expr(e);
                        }
                    }
                    self.stmts(&c.body);
                }
            }
            StmtKind::Block(b) => self.stmts(&b.statements),
            StmtKind::Function(f) => {
                self.params(&f.params);
                self.stmts(&f.body.statements);
            }
            StmtKind::Class(c) => {
                for m in &c.members {
                    match &m.kind {
                        MemberKind::Field { init, .. } => {
                            if let Some(e) = init {
                                self.expr(e);
                            }
                        }
                        MemberKind::Method { params, body, .. }
                        | MemberKind::Constructor { params, body } => {
                            self.params(params);
                            self.stmts(&body.statements);
                        }
                    }
                }
            }
            StmtKind::Export(ExportDecl::Decl(inner)) => self.stmt(inner),
            _ => {}
        }
    }

    fn if_stmt(&mut self, i: &IfStmt) {
        self.expr(&i.cond);
        self.body(&i.then_body);
        if let Some(e) = &i.else_branch {
            match &e.kind {
                ElseKind::If(inner) => self.if_stmt(inner),
                ElseKind::Else(b) => self.body(b),
            }
        }
    }

    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Ident(n) => *self.uses.entry(n.clone()).or_default() += 1,
            ExprKind::Index { target, .. } => {
                self.preserve(target);
                for x in sub_exprs(e) {
                    self.expr(x);
                }
            }
            ExprKind::Call { callee, args } => {
                if let ExprKind::Ident(n) = &callee.kind
                    && MAP_READERS.contains(&n.as_str())
                    && let Some(m) = args.first()
                {
                    self.preserve(m);
                }
                for x in sub_exprs(e) {
                    self.expr(x);
                }
            }
            ExprKind::Binary {
                op, left, right, ..
            } if op.is_assignment() => {
                let target = strip_parens(strip_non_null(left));
                match &target.kind {
                    ExprKind::Ident(_) => self.reassign(target),
                    ExprKind::Index { target: m, .. }
                        if *op == BinaryOp::CoalesceAssign
                            || (*op == BinaryOp::Assign && !null_free(right)) =>
                    {
                        if let ExprKind::Ident(n) = &strip_parens(m).kind {
                            self.cells_may_be_null.insert(n.clone());
                        }
                    }
                    _ => {}
                }
                self.expr(left);
                self.expr(right);
            }
            ExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec,
                operand,
                ..
            }
            | ExprKind::Postfix {
                op: PostfixOp::Inc | PostfixOp::Dec,
                operand,
                ..
            } => {
                self.reassign(operand);
                self.expr(operand);
            }
            ExprKind::Function(f) => {
                self.params(&f.params);
                self.stmts(&f.body.statements);
            }
            ExprKind::Lambda(l) => match &l.body {
                LambdaBody::Block(b) => self.stmts(&b.statements),
                LambdaBody::Expr(x) => self.expr(x),
            },
            _ => {
                for x in sub_exprs(e) {
                    self.expr(x);
                }
            }
        }
    }
}

/// The deepest ternary nesting through branches the official compiler accepts.
const MAX_TERNARY_DEPTH: u32 = 64;

fn strip_parens(mut e: &Expr) -> &Expr {
    while let ExprKind::Paren(x) = &e.kind {
        e = x;
    }
    e
}

/// A value that is never null whatever its type (oracle `isNullFree`): a literal, `new` of a
/// class, or an operator whose result is a number or a boolean.
fn null_free(e: &Expr) -> bool {
    use BinaryOp::*;
    match &strip_parens(e).kind {
        ExprKind::Number(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::Array(_)
        | ExprKind::Map(_)
        | ExprKind::Set(_)
        | ExprKind::Interval(_)
        | ExprKind::Object(_) => true,
        ExprKind::Unary { op, .. } => matches!(
            op,
            UnaryOp::Neg | UnaryOp::Not | UnaryOp::NotKeyword | UnaryOp::BitNot | UnaryOp::New
        ),
        ExprKind::Binary { op, .. } => matches!(
            op,
            Add | Sub
                | Mul
                | Div
                | IntDiv
                | Mod
                | Pow
                | Lt
                | Le
                | Gt
                | Ge
                | Eq
                | Ne
                | StrictEq
                | StrictNe
                | Instanceof
                | In
                | NotIn
                | And
                | Or
                | Xor
                | BitAnd
                | BitOr
                | BitXor
                | Shl
                | Shr
                | UShr
        ),
        _ => false,
    }
}
