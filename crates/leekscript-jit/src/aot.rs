//! Ahead-of-time code generation, for `leekscript-aot` (compiled AI plugins).
//!
//! The JIT bakes the addresses of the runtime helpers and of the IR nodes into the code it
//! generates. Code compiled ahead of time cannot: it is written to an object file and loaded
//! later, in another process, next to a program decoded again from the plugin. Its bodies
//! therefore take a fourth argument, a **table** of pointer-sized entries:
//!
//! * entries `0 .. HELPER_COUNT`: the addresses of the helpers ([`helper_table`]), called
//!   indirectly with the C calling convention;
//! * the following entries: the program references the code uses ([`Ref`]) — the address of
//!   an IR node, numbered per [`NodeKind`] in the deterministic order of [`NodeTable`], or of
//!   an inline cache the loader allocates.
//!
//! The code generator is the JIT's (same translation, same results); only these two kinds of
//! constants are read from the table instead.
//!
//! Signature of a body compiled ahead of time ([`AotEntry`]):
//! `extern "C" fn(body: *mut Body, counter: *mut i64, limit: *mut i64, ctx: *const NativeCtx,
//! table: *const usize) -> i32`, returning 0 at the end of the body, 3 after a `return` and 4
//! after an error.

use std::hash::Hasher;

use cranelift_module::{DataDescription, Linkage, Module};
use cranelift_object::ObjectModule;
use leekscript_vm::ir::{
    Callee, Conv, Expr, FieldDef, Func, Param, Place, Program, SetElem, Stmt, SwitchClause,
};

use crate::codegen::{self, AotRefs, Compiler, Coverage};
use crate::{JitError, analysis};

/// The signature of a body compiled ahead of time.
pub type AotEntry =
    extern "C" fn(*mut u8, *mut i64, *mut i64, *const crate::NativeCtx, *const usize) -> i32;

/// Number of helpers at the start of the table.
pub fn helper_count() -> usize {
    codegen::helper_defs().count()
}

/// The helpers' addresses, in table order.
pub fn helper_table() -> Vec<usize> {
    codegen::helper_defs()
        .map(|(_, p, ..)| p as usize)
        .collect()
}

/// A fingerprint of the helpers' names and signatures in table order and of the runtime
/// layout the code works with in place (FNV-1a): a plugin built against another helper table,
/// or by a build whose values, `Rc`s, instances, arrays or vectors are laid out differently,
/// is refused.
pub fn helper_fingerprint() -> u64 {
    let mut h = Fnv64::default();
    for (name, _, params, results) in codegen::helper_defs() {
        for part in [name, "(", params, ")", results, ";"] {
            h.write(part.as_bytes());
        }
    }
    match crate::native::layout() {
        Some(l) => {
            h.write(b"layout:");
            for x in [
                l.rc_value,
                l.rc_strong,
                l.str_rc,
                l.inst_class,
                l.inst_fields,
                l.array_items,
                l.class_statics,
                l.vec_ptr,
                l.vec_len,
                i32::from(l.pos_file_low),
            ] {
                h.write(&x.to_le_bytes());
            }
        }
        None => h.write(b"no layout"),
    }
    h.finish()
}

/// FNV-1a, 64 bits (stable across builds and platforms, unlike `DefaultHasher`).
#[derive(Debug, Clone, Copy)]
pub struct Fnv64(u64);

impl Default for Fnv64 {
    fn default() -> Self {
        Fnv64(0xcbf2_9ce4_8422_2325)
    }
}

impl Hasher for Fnv64 {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
}

/// The kinds of IR nodes compiled code refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NodeKind {
    /// [`Expr`].
    Expr,
    /// [`Stmt`].
    Stmt,
    /// [`Place`].
    Place,
    /// [`Conv`].
    Conv,
    /// [`Callee`].
    Callee,
    /// A member name (`String`) held by a node.
    Name,
}

impl NodeKind {
    /// Every kind, in [`NodeKind::code`] order.
    pub const ALL: [NodeKind; 6] = [
        NodeKind::Expr,
        NodeKind::Stmt,
        NodeKind::Place,
        NodeKind::Conv,
        NodeKind::Callee,
        NodeKind::Name,
    ];

    /// Its serialised code.
    pub fn code(self) -> u8 {
        self as u8
    }

    /// The kind of a serialised code.
    pub fn from_code(code: u8) -> Option<NodeKind> {
        NodeKind::ALL.get(usize::from(code)).copied()
    }
}

/// A program reference of compiled code (an entry of the table after the helpers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ref {
    /// The node of that kind with that ordinal in [`NodeTable`] order.
    Node(NodeKind, u32),
    /// A fresh inline cache of a field read ([`crate::FieldCache`], initially empty).
    Cache,
}

/// The addresses of the nodes of a program, per kind, in a deterministic depth-first order
/// (the same for a program and for its copy decoded from a plugin).
#[derive(Debug, Default, Clone)]
pub struct NodeTable {
    nodes: [Vec<usize>; 6],
}

impl NodeTable {
    /// Indexes the nodes of `program`.
    pub fn new(program: &Program) -> NodeTable {
        let mut t = NodeTable::default();
        for f in &program.funcs {
            t.func(f);
        }
        for c in &program.classes {
            for f in c.fields.iter().chain(&c.static_fields) {
                t.field(f);
            }
        }
        t
    }

    /// The addresses of the nodes of a kind, in order.
    pub fn addresses(&self, kind: NodeKind) -> &[usize] {
        &self.nodes[kind as usize]
    }

    /// The address of the node of that kind and ordinal.
    pub fn get(&self, kind: NodeKind, ordinal: u32) -> Option<usize> {
        self.nodes[kind as usize].get(ordinal as usize).copied()
    }

    fn push<T>(&mut self, kind: NodeKind, x: &T) {
        self.nodes[kind as usize].push(std::ptr::from_ref(x) as usize);
    }

    fn func(&mut self, f: &Func) {
        for Param { conv, default, .. } in &f.params {
            self.conv(conv);
            if let Some((e, _)) = default {
                self.expr(e);
            }
        }
        self.stmts(&f.body);
        self.conv(&f.ret);
    }

    fn field(&mut self, f: &FieldDef) {
        self.conv(&f.conv);
        self.conv(&f.init_conv);
        if let Some(e) = &f.init {
            self.expr(e);
        }
    }

    fn name(&mut self, s: &String) {
        self.push(NodeKind::Name, s);
    }

    fn conv(&mut self, c: &Conv) {
        self.push(NodeKind::Conv, c);
        match c {
            Conv::Array(_, e) | Conv::Set(_, e) => self.conv(e),
            Conv::Map(_, k, v) => {
                self.conv(k);
                self.conv(v);
            }
            Conv::Union(_, ms) => {
                for m in ms {
                    self.conv(m);
                }
            }
            Conv::None
            | Conv::Int(_)
            | Conv::Real(_)
            | Conv::Bool(_)
            | Conv::Big(_)
            | Conv::Str(_)
            | Conv::Interval(_)
            | Conv::Object(_)
            | Conv::Function(_)
            | Conv::ClassValue(_)
            | Conv::Instance(..)
            | Conv::Null => {}
        }
    }

    fn stmts(&mut self, ss: &[Stmt]) {
        for s in ss {
            self.stmt(s);
        }
    }

    fn opt(&mut self, e: Option<&Expr>) {
        if let Some(e) = e {
            self.expr(e);
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        stacker::maybe_grow(64 * 1024, 1024 * 1024, || self.stmt_inner(s));
    }

    fn stmt_inner(&mut self, s: &Stmt) {
        self.push(NodeKind::Stmt, s);
        match s {
            Stmt::Line(..) | Stmt::Break | Stmt::Continue => {}
            Stmt::Expr(e, _) | Stmt::Result(e, _) => self.expr(e),
            Stmt::Decl { init, conv, .. } | Stmt::Global { init, conv, .. } => {
                self.opt(init.as_ref());
                self.conv(conv);
            }
            Stmt::Return(e, _) | Stmt::ReturnOpt(e, _) => self.opt(e.as_ref()),
            Stmt::If(c, a, b) => {
                self.expr(c);
                self.stmts(a);
                self.stmts(b);
            }
            Stmt::While(c, body) => {
                self.expr(c);
                self.stmts(body);
            }
            Stmt::DoWhile(body, c) => {
                self.stmts(body);
                self.expr(c);
            }
            Stmt::For {
                init,
                cond,
                incr,
                body,
            } => {
                self.stmts(init);
                self.expr(cond);
                self.expr(incr);
                self.stmts(body);
            }
            Stmt::ForIn {
                key,
                value,
                iterable,
                body,
                ..
            } => {
                if let Some(k) = key {
                    self.place(k);
                }
                self.place(value);
                self.expr(iterable);
                self.stmts(body);
            }
            Stmt::Switch {
                subject, clauses, ..
            } => {
                self.expr(subject);
                for SwitchClause { labels, body, .. } in clauses {
                    for l in labels {
                        self.expr(l);
                    }
                    self.stmts(body);
                }
            }
            Stmt::Block(body) => self.stmts(body),
        }
    }

    fn place(&mut self, p: &Place) {
        self.push(NodeKind::Place, p);
        match p {
            Place::Local(_, c)
            | Place::Boxed(_, c)
            | Place::Capture(_, c)
            | Place::Global(_, c) => {
                self.conv(c);
            }
            Place::ThisField(n) | Place::Static(_, n) => self.name(n),
            Place::Index(o, k, kc, ec) => {
                self.expr(o);
                self.expr(k);
                self.conv(kc);
                self.conv(ec);
            }
            Place::Member(o, n) => {
                self.expr(o);
                self.name(n);
            }
            Place::Invalid => {}
        }
    }

    fn callee(&mut self, c: &Callee) {
        self.push(NodeKind::Callee, c);
        match c {
            Callee::User(_)
            | Callee::System(_)
            | Callee::Host(_)
            | Callee::Namespace(_)
            | Callee::SuperCtor(_)
            | Callee::New(_)
            | Callee::NewBuiltin(_)
            | Callee::Overloads(_) => {}
            Callee::Value(e) => self.expr(e),
            Callee::Method(o, n, ..) => {
                self.expr(o);
                self.name(n);
            }
            Callee::ThisMethod(_, n)
            | Callee::SuperMethod(_, n)
            | Callee::Static(_, n)
            | Callee::ThisClassStatic(_, n) => self.name(n),
            Callee::Index(o, k) => {
                self.expr(o);
                self.expr(k);
            }
        }
    }

    fn expr(&mut self, e: &Expr) {
        stacker::maybe_grow(64 * 1024, 1024 * 1024, || self.expr_inner(e));
    }

    fn expr_inner(&mut self, e: &Expr) {
        self.push(NodeKind::Expr, e);
        match e {
            Expr::Const(_)
            | Expr::BigLit(_)
            | Expr::Local(_)
            | Expr::Boxed(_)
            | Expr::Capture(_)
            | Expr::Global(_)
            | Expr::This
            | Expr::SuperThis
            | Expr::FuncValue(_)
            | Expr::SystemValue(_)
            | Expr::HostValue(_)
            | Expr::ClassValue(_)
            | Expr::ThisClass(_)
            | Expr::BuiltinClass(_)
            | Expr::Closure(..)
            | Expr::IsNullFalse => {}
            Expr::ThisField(n) | Expr::Static(_, n) | Expr::MethodValue(_, n, _) => self.name(n),
            Expr::Required(x)
            | Expr::Unary(_, x)
            | Expr::Charge(x, _)
            | Expr::Low64(x)
            | Expr::Left(x)
            | Expr::Copy(x)
            | Expr::CopyResult(x)
            | Expr::TypedTarget(x, _)
            | Expr::CellReturn(x)
            | Expr::PassReturn(x) => self.expr(x),
            Expr::Cast(x, c)
            | Expr::As(x, c)
            | Expr::ArgCast(x, c, _)
            | Expr::CheckElem(x, c)
            | Expr::NonNull(x, c)
            | Expr::Unbox(x, c) => {
                self.expr(x);
                self.conv(c);
            }
            Expr::Array(xs) | Expr::LegacyArray(xs) | Expr::Template(xs) => {
                for x in xs {
                    self.expr(x);
                }
            }
            Expr::Map(es) | Expr::LegacyMap(es) => {
                for (k, v) in es {
                    self.expr(k);
                    self.expr(v);
                }
            }
            Expr::Set(es) => {
                for x in es {
                    match x {
                        SetElem::Value(v) => self.expr(v),
                        SetElem::Range(a, b) => {
                            self.expr(a);
                            self.expr(b);
                        }
                    }
                }
            }
            Expr::Interval { lower, upper, .. } => {
                self.opt(lower.as_deref());
                self.opt(upper.as_deref());
            }
            Expr::Object(fs) => {
                for (n, x) in fs {
                    self.name(n);
                    self.expr(x);
                }
            }
            Expr::Binary(_, a, b)
            | Expr::And(a, b)
            | Expr::Or(a, b)
            | Expr::Coalesce(a, b)
            | Expr::Elvis(a, b) => {
                self.expr(a);
                self.expr(b);
            }
            Expr::Ternary(c, a, b) => {
                self.expr(c);
                self.expr(a);
                self.expr(b);
            }
            Expr::Assign(p, v) | Expr::Compound(_, p, v) | Expr::CoalesceAssign(p, v) => {
                self.place(p);
                self.expr(v);
            }
            Expr::IncDec { place, .. } => self.place(place),
            Expr::Call(c, args) => {
                self.callee(c);
                for a in args {
                    self.expr(a);
                }
            }
            Expr::Index(o, k, _, c) => {
                self.expr(o);
                self.expr(k);
                self.conv(c);
            }
            Expr::Slice(o, a, b, c, _) => {
                self.expr(o);
                self.opt(a.as_deref());
                self.opt(b.as_deref());
                self.opt(c.as_deref());
            }
            Expr::Member(o, n, _) => {
                self.expr(o);
                self.name(n);
            }
            Expr::Match(x, arms) => {
                self.expr(x);
                for (labels, v) in arms {
                    for l in labels.iter().flatten() {
                        self.expr(l);
                    }
                    self.expr(v);
                }
            }
            Expr::Alias(p, _) | Expr::RefArg(p) => self.place(p),
        }
    }
}

/// A body compiled ahead of time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyCode {
    /// Its exported symbol.
    pub symbol: String,
    /// Value temporaries it uses.
    pub temps: u32,
    /// `for … in` walks it uses.
    pub iters: u32,
    /// Dynamic slots and the temporary holding each one's non-scalar value (moved back to
    /// the frame when the body ends).
    pub dyn_slots: Vec<(usize, u32)>,
    /// Parameters (frame slot, temporary) the body reads from temporaries.
    pub params: Vec<(usize, u32)>,
    /// Frame slots the body uses (the first ones).
    pub frame_slots: usize,
}

/// The code of a program compiled ahead of time.
#[derive(Debug, Clone, Default)]
pub struct ProgramCode {
    /// Per function: its compiled body (`None`: interpreted).
    pub bodies: Vec<Option<BodyCode>>,
    /// The program references of the table, in order (after the helpers).
    pub refs: Vec<Ref>,
    /// How the IR nodes are executed.
    pub coverage: Coverage,
}

/// An object file being filled with compiled programs and data, for the host's ISA and
/// features (position-independent code).
pub struct ObjectCompiler {
    c: Compiler<ObjectModule>,
}

impl std::fmt::Debug for ObjectCompiler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObjectCompiler")
            .field("target", &self.target())
            .finish_non_exhaustive()
    }
}

impl ObjectCompiler {
    /// A new object file (`name`: its module name).
    pub fn new(name: &str) -> Result<ObjectCompiler, JitError> {
        Ok(ObjectCompiler {
            c: Compiler::object(name)?,
        })
    }

    /// The target triple.
    pub fn target(&self) -> String {
        self.c.module.isa().triple().to_string()
    }

    /// The ISA features the code may use (enabled boolean ISA flags).
    pub fn isa_features(&self) -> Vec<String> {
        enabled_flags(self.c.module.isa())
    }

    /// Compiles the bodies of `program` (language version `version`; version 1 programs
    /// are interpreted: no bodies) as exported functions `<prefix><function index>`.
    pub fn add_program(
        &mut self,
        program: &Program,
        version: u32,
        prefix: &str,
    ) -> Result<ProgramCode, JitError> {
        let mut code = ProgramCode {
            bodies: vec![None; program.funcs.len()],
            ..ProgramCode::default()
        };
        if version < 2 {
            return Ok(code);
        }
        self.c.legacy = version < 4;
        self.c.pre5 = version < 5;
        let mut refs = AotRefs::new(program);
        for fi in 0..program.funcs.len() {
            let facts = analysis::analyze(program, fi);
            let symbol = format!("{prefix}{fi}");
            let layout = self
                .c
                .compile_aot(program, fi, &facts, &symbol, &mut refs)?;
            code.coverage.add(&layout.coverage);
            code.bodies[fi] = Some(BodyCode {
                symbol,
                temps: layout.temps,
                iters: layout.iters,
                dyn_slots: layout.dyn_slots,
                params: layout.params,
                frame_slots: layout.frame_slots,
            });
        }
        code.refs = refs.refs;
        Ok(code)
    }

    /// Adds an exported read-only data object.
    pub fn add_data(&mut self, symbol: &str, bytes: Vec<u8>, align: u64) -> Result<(), JitError> {
        let m = &mut self.c.module;
        let id = m
            .declare_data(symbol, Linkage::Export, false, false)
            .map_err(codegen::err)?;
        let mut d = DataDescription::new();
        d.define(bytes.into_boxed_slice());
        d.set_align(align);
        m.define_data(id, &d).map_err(codegen::err)?;
        Ok(())
    }

    /// The object file.
    pub fn finish(self) -> Result<Vec<u8>, JitError> {
        self.c
            .module
            .finish()
            .emit()
            .map_err(|e| JitError::Codegen(e.to_string()))
    }
}

/// The ISA features of the host (enabled boolean ISA flags of the native ISA).
pub fn host_isa_features() -> Result<Vec<String>, JitError> {
    let isa = codegen::native_isa(false)?;
    Ok(enabled_flags(isa.as_ref()))
}

/// The host's target triple, as [`ObjectCompiler::target`] names it.
pub fn host_target() -> Result<String, JitError> {
    Ok(codegen::native_isa(false)?.triple().to_string())
}

fn enabled_flags(isa: &dyn cranelift_codegen::isa::TargetIsa) -> Vec<String> {
    isa.isa_flags()
        .iter()
        .filter(|v| v.as_bool() == Some(true))
        .map(|v| v.name.to_owned())
        .collect()
}
