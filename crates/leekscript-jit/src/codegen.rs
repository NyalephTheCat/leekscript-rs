//! Translation of IR function bodies to Cranelift IR.
//!
//! A compiled body has the signature `fn(body: *mut Body, counter: *mut i64, limit: *mut i64,
//! ctx: *const NativeCtx) -> i32` and returns 0 at the end of the body, 3 after a `return`
//! (value stored in the body) and 4 after an error (recorded in the body).
//!
//! Values are represented three ways at compile time:
//!
//! * static scalars (integer, real, boolean) in machine registers, when the analysis proves
//!   the kind ([`crate::analysis::kind`]) — including the *native* slots;
//! * dynamic values: a run-time tag (`TAG_*` of `leekscript_vm`) and 64 bits in registers,
//!   the value itself living in a value temporary of the body only when it is not a scalar
//!   (or when a helper produced it). Untyped plain locals out of the interpreter's reach are
//!   kept this way (*dynamic* slots): reading or writing a scalar costs no call;
//! * values in the interpreter's frame (captured variables, slots a node handed to the
//!   interpreter can reach), read and written by helpers.
//!
//! Native: control flow, the static charges (inline add to the counter and limit check where
//! the interpreter checks), the statement position, scalar and dynamic slots, the integer,
//! real and boolean operators and comparisons whenever the operands' tags are scalar,
//! truthiness, `null` tests, `abs` / `min` / `max` on numbers; with the runtime layout
//! ([`crate::native`]), the value temporaries, the returned value, `count` on arrays and the
//! common cases of field writes, of field, element, global, static and `this` reads and of
//! array walks, in place. Through helpers, one node at a time: everything else (the
//! interpreter's own operations on value temporaries). Handed whole to the interpreter: the
//! nodes of [`crate::analysis::expr_fallback`] and [`crate::analysis::stmt_fallback`].

use std::collections::HashMap;

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block, FuncRef, InstBuilder, InstructionData, MemFlagsData, Opcode, SigRef,
    Signature, StackSlotData, StackSlotKind, UserFuncName, Value, types,
};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module, ModuleError};
use cranelift_object::{ObjectBuilder, ObjectModule};

use leekscript_runtime::Value as LsValue;
use leekscript_runtime::stdlib::FnDef;
use leekscript_vm::ir::{BinOp, Callee, Conv, Expr, FuncIdx, Place, Program, Stmt, UnOp};
use leekscript_vm::{NO_TEMP, TAG_BOOL, TAG_INT, TAG_NULL, TAG_REAL, TAG_REF};

use crate::analysis::{self, Facts, Kind};
use crate::aot::{NodeKind, Ref};
use crate::helpers as h;
use crate::native::{self, FieldCache, RtLayout};

/// Tag returned by a helper that failed.
const TAG_ERR: i64 = 5;

/// Native code statistics (IR nodes by how they are executed).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Coverage {
    /// Nodes executed natively (no call, at least on their fast path).
    pub native: usize,
    /// Nodes executed by a runtime helper (one node at a time).
    pub helper: usize,
    /// Nodes handed to the interpreter (with their whole subtree).
    pub interpreted: usize,
}

impl Coverage {
    pub(crate) fn add(&mut self, o: &Coverage) {
        self.native += o.native;
        self.helper += o.helper;
        self.interpreted += o.interpreted;
    }
}

/// The helpers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
enum H {
    Line,
    GetLine,
    Fail,
    Eval,
    Exec,
    Local,
    Global,
    LoadSlot,
    StoreSlot,
    Clone,
    BoxInt,
    BoxReal,
    BoxBool,
    BoxDyn,
    IntSlot,
    RealSlot,
    BoolSlot,
    Truthy,
    Drop,
    Mov,
    Ret,
    Post1,
    Default,
    Convert,
    Binary,
    BinaryBool,
    Member,
    ThisField,
    Static,
    Peek,
    IndexOf,
    Array,
    LegacyMap,
    MapNew,
    MapInsert,
    ObjectNew,
    ObjectSet,
    Call,
    CallSystem,
    CallHost,
    CallUser,
    CallThis,
    CallMethod,
    WriteField,
    Write,
    WriteObj,
    CompoundOld,
    CompoundFinish,
    CompoundObj,
    CompoundDyn,
    IncDecObj,
    IncDecDyn,
    Decl,
    GlobalBegin,
    GlobalSet,
    IterStart,
    IterNext,
    IterEnd,
    LongPow,
    LegacyIntPow,
    JavaPow,
    Fmod,
}

const HELPER_COUNT: usize = H::Fmod as usize + 1;

const ALL: [H; HELPER_COUNT] = [
    H::Line,
    H::GetLine,
    H::Fail,
    H::Eval,
    H::Exec,
    H::Local,
    H::Global,
    H::LoadSlot,
    H::StoreSlot,
    H::Clone,
    H::BoxInt,
    H::BoxReal,
    H::BoxBool,
    H::BoxDyn,
    H::IntSlot,
    H::RealSlot,
    H::BoolSlot,
    H::Truthy,
    H::Drop,
    H::Mov,
    H::Ret,
    H::Post1,
    H::Default,
    H::Convert,
    H::Binary,
    H::BinaryBool,
    H::Member,
    H::ThisField,
    H::Static,
    H::Peek,
    H::IndexOf,
    H::Array,
    H::LegacyMap,
    H::MapNew,
    H::MapInsert,
    H::ObjectNew,
    H::ObjectSet,
    H::Call,
    H::CallSystem,
    H::CallHost,
    H::CallUser,
    H::CallThis,
    H::CallMethod,
    H::WriteField,
    H::Write,
    H::WriteObj,
    H::CompoundOld,
    H::CompoundFinish,
    H::CompoundObj,
    H::CompoundDyn,
    H::IncDecObj,
    H::IncDecDyn,
    H::Decl,
    H::GlobalBegin,
    H::GlobalSet,
    H::IterStart,
    H::IterNext,
    H::IterEnd,
    H::LongPow,
    H::LegacyIntPow,
    H::JavaPow,
    H::Fmod,
];

impl H {
    /// Symbol name, address, parameter and result types (`P` pointer, `I` i64, `W` i32,
    /// `F` f64; helpers taking the out pointer list it last as `O`).
    fn def(self) -> (&'static str, *const u8, &'static str, &'static str) {
        match self {
            H::Line => ("ls_line", h::h_line as *const u8, "PI", ""),
            H::GetLine => ("ls_get_line", h::h_get_line as *const u8, "P", "I"),
            H::Fail => ("ls_fail", h::h_fail as *const u8, "PII", ""),
            H::Eval => ("ls_eval", h::h_eval as *const u8, "PII", "W"),
            H::Exec => ("ls_exec", h::h_exec as *const u8, "PI", "W"),
            H::Local => ("ls_local", h::h_local as *const u8, "PII", "W"),
            H::Global => ("ls_global", h::h_global as *const u8, "PII", "W"),
            H::LoadSlot => ("ls_load_slot", h::h_load_slot as *const u8, "PII", "W"),
            H::StoreSlot => ("ls_store_slot", h::h_store_slot as *const u8, "PIIW", ""),
            H::Clone => ("ls_clone", h::h_clone as *const u8, "PII", ""),
            H::BoxInt => ("ls_box_int", h::h_box_int as *const u8, "PII", ""),
            H::BoxReal => ("ls_box_real", h::h_box_real as *const u8, "PIF", ""),
            H::BoxBool => ("ls_box_bool", h::h_box_bool as *const u8, "PIW", ""),
            H::BoxDyn => ("ls_box_dyn", h::h_box_dyn as *const u8, "PIWI", ""),
            H::IntSlot => ("ls_int_slot", h::h_int_slot as *const u8, "PI", "I"),
            H::RealSlot => ("ls_real_slot", h::h_real_slot as *const u8, "PI", "F"),
            H::BoolSlot => ("ls_bool_slot", h::h_bool_slot as *const u8, "PI", "W"),
            H::Truthy => ("ls_truthy", h::h_truthy as *const u8, "PI", "W"),
            H::Drop => ("ls_drop", h::h_drop as *const u8, "PI", ""),
            H::Mov => ("ls_mov", h::h_mov as *const u8, "PII", ""),
            H::Ret => ("ls_ret", h::h_ret as *const u8, "PI", ""),
            H::Post1 => ("ls_post1", h::h_post1 as *const u8, "PIII", "W"),
            H::Default => ("ls_default", h::h_default as *const u8, "PII", "W"),
            H::Convert => ("ls_convert", h::h_convert as *const u8, "PIII", "W"),
            H::Binary => ("ls_binary", h::h_binary as *const u8, "PIIII", "W"),
            H::BinaryBool => ("ls_binary_bool", h::h_binary_bool as *const u8, "PIII", "W"),
            H::Member => ("ls_member", h::h_member as *const u8, "PIIIII", "W"),
            H::ThisField => ("ls_this_field", h::h_this_field as *const u8, "PIII", "W"),
            H::Static => ("ls_static", h::h_static as *const u8, "PIII", "W"),
            H::Peek => ("ls_peek", h::h_peek as *const u8, "PIO", "W"),
            H::IndexOf => ("ls_index_of", h::h_index_of as *const u8, "PIIIIIII", "W"),
            H::Array => ("ls_array", h::h_array as *const u8, "PIIII", "W"),
            H::LegacyMap => ("ls_legacy_map", h::h_legacy_map as *const u8, "PIII", "W"),
            H::MapNew => ("ls_map_new", h::h_map_new as *const u8, "PI", "W"),
            H::MapInsert => ("ls_map_insert", h::h_map_insert as *const u8, "PIII", "W"),
            H::ObjectNew => ("ls_object_new", h::h_object_new as *const u8, "PI", "W"),
            H::ObjectSet => ("ls_object_set", h::h_object_set as *const u8, "PIII", "W"),
            H::Call => ("ls_call", h::h_call as *const u8, "PIIIIII", "W"),
            H::CallSystem => (
                "ls_call_system",
                h::h_call_system as *const u8,
                "PIIII",
                "W",
            ),
            H::CallHost => ("ls_call_host", h::h_call_host as *const u8, "PIIII", "W"),
            H::CallUser => ("ls_call_user", h::h_call_user as *const u8, "PIIII", "W"),
            H::CallThis => ("ls_call_this", h::h_call_this as *const u8, "PIIIII", "W"),
            H::CallMethod => (
                "ls_call_method",
                h::h_call_method as *const u8,
                "PIIIIII",
                "W",
            ),
            H::WriteField => (
                "ls_write_field",
                h::h_write_field as *const u8,
                "PIIIII",
                "W",
            ),
            H::Write => ("ls_write", h::h_write as *const u8, "PIII", "W"),
            H::WriteObj => ("ls_write_obj", h::h_write_obj as *const u8, "PIIIII", "W"),
            H::CompoundOld => (
                "ls_compound_old",
                h::h_compound_old as *const u8,
                "PII",
                "W",
            ),
            H::CompoundFinish => (
                "ls_compound_finish",
                h::h_compound_finish as *const u8,
                "PIIII",
                "W",
            ),
            H::CompoundObj => (
                "ls_compound_obj",
                h::h_compound_obj as *const u8,
                "PIIIII",
                "W",
            ),
            H::CompoundDyn => (
                "ls_compound_dyn",
                h::h_compound_dyn as *const u8,
                "PIIII",
                "W",
            ),
            H::IncDecObj => ("ls_incdec_obj", h::h_incdec_obj as *const u8, "PIIII", "W"),
            H::IncDecDyn => ("ls_incdec_dyn", h::h_incdec_dyn as *const u8, "PIIIO", "W"),
            H::Decl => ("ls_decl", h::h_decl as *const u8, "PII", "W"),
            H::GlobalBegin => ("ls_global_begin", h::h_global_begin as *const u8, "PI", "W"),
            H::GlobalSet => ("ls_global_set", h::h_global_set as *const u8, "PII", "W"),
            H::IterStart => ("ls_iter_start", h::h_iter_start as *const u8, "PIII", "W"),
            H::IterNext => ("ls_iter_next", h::h_iter_next as *const u8, "PIIIO", "W"),
            H::IterEnd => ("ls_iter_end", h::h_iter_end as *const u8, "PI", ""),
            H::LongPow => ("ls_long_pow", h::h_long_pow as *const u8, "II", "I"),
            H::LegacyIntPow => (
                "ls_legacy_int_pow",
                h::h_legacy_int_pow as *const u8,
                "II",
                "I",
            ),
            H::JavaPow => ("ls_java_pow", h::h_java_pow as *const u8, "FF", "F"),
            H::Fmod => ("ls_fmod", h::h_fmod as *const u8, "FF", "F"),
        }
    }

    /// Whether the helper takes the out pointer (last parameter).
    fn takes_out(self) -> bool {
        self.def().2.ends_with('O')
    }

    /// The kind of IR node the helper's first argument (after the body) is the address of,
    /// when it takes one through [`Gen::call`].
    fn node(self) -> Option<NodeKind> {
        Some(match self {
            H::Eval
            | H::Post1
            | H::Binary
            | H::BinaryBool
            | H::Member
            | H::ThisField
            | H::Static
            | H::IndexOf
            | H::IncDecObj
            | H::IncDecDyn
            | H::CompoundOld
            | H::CompoundFinish
            | H::CompoundObj
            | H::CompoundDyn => NodeKind::Expr,
            H::Exec | H::Decl | H::GlobalSet | H::IterStart => NodeKind::Stmt,
            H::Default | H::Convert => NodeKind::Conv,
            H::Write | H::WriteObj | H::WriteField => NodeKind::Place,
            H::Call | H::CallSystem | H::CallThis | H::CallMethod => NodeKind::Callee,
            H::ObjectSet => NodeKind::Name,
            _ => return None,
        })
    }

    /// Whether the helper may raise an error, run LeekScript code or read the statement
    /// position (the position is flushed before it is called).
    fn needs_line(self) -> bool {
        !matches!(
            self,
            H::Line
                | H::GetLine
                | H::Fail
                | H::Local
                | H::Global
                | H::LoadSlot
                | H::Peek
                | H::StoreSlot
                | H::Clone
                | H::BoxInt
                | H::BoxReal
                | H::BoxBool
                | H::BoxDyn
                | H::IntSlot
                | H::RealSlot
                | H::BoolSlot
                | H::Truthy
                | H::Drop
                | H::Mov
                | H::Ret
                | H::GlobalBegin
                | H::IterEnd
                | H::LongPow
                | H::LegacyIntPow
                | H::JavaPow
                | H::Fmod
        )
    }
}

fn ty(c: char) -> types::Type {
    match c {
        'P' | 'I' | 'O' => types::I64,
        'W' => types::I32,
        _ => types::F64,
    }
}

/// The names, addresses and signatures of the helpers, in table order (ahead-of-time code
/// calls them through a table of their addresses, [`crate::aot`]).
pub(crate) fn helper_defs()
-> impl Iterator<Item = (&'static str, *const u8, &'static str, &'static str)> {
    ALL.into_iter().map(H::def)
}

/// A module being filled with compiled bodies: JIT (`JITModule`, helpers and IR nodes reached
/// by address) or ahead of time (`ObjectModule`, both reached through the table passed as
/// the bodies' fourth argument).
pub(crate) struct Compiler<M: Module> {
    pub(crate) module: M,
    ctx: cranelift_codegen::Context,
    fctx: FunctionBuilderContext,
    /// The imported helpers (JIT only).
    helpers: Vec<FuncId>,
    body_sig: Signature,
    /// The program is of version 2 or 3 (legacy arrays and library).
    pub(crate) legacy: bool,
    /// The program is of version 4 or less (integer power through the double power).
    pub(crate) pre5: bool,
}

/// The references of ahead-of-time code to the program it was generated from: IR nodes and
/// inline caches, numbered in the order of the bodies' table (after the helpers).
pub(crate) struct AotRefs {
    /// Ordinal of each node by kind and address ([`crate::aot::NodeTable`] order).
    index: HashMap<(NodeKind, usize), u32>,
    /// The table's references, in order.
    pub(crate) refs: Vec<Ref>,
    seen: HashMap<Ref, u32>,
    /// A node the code refers to and the index does not know (a code generator bug).
    missing: Option<NodeKind>,
}

impl AotRefs {
    pub(crate) fn new(program: &Program) -> AotRefs {
        let table = crate::aot::NodeTable::new(program);
        let mut index = HashMap::new();
        for kind in NodeKind::ALL {
            for (i, &a) in table.addresses(kind).iter().enumerate() {
                index.entry((kind, a)).or_insert(i as u32);
            }
        }
        AotRefs {
            index,
            refs: Vec::new(),
            seen: HashMap::new(),
            missing: None,
        }
    }

    /// The table slot (after the helpers) of a reference.
    fn slot(&mut self, r: Ref) -> u32 {
        if let Some(&i) = self.seen.get(&r) {
            return i;
        }
        let i = self.refs.len() as u32;
        self.refs.push(r);
        if !matches!(r, Ref::Cache) {
            self.seen.insert(r, i);
        }
        i
    }
}

/// A compiled body's layout.
pub(crate) struct Layout {
    pub(crate) id: FuncId,
    pub(crate) temps: u32,
    pub(crate) iters: u32,
    /// Dynamic slots and the temporary holding each one's non-scalar value.
    pub(crate) dyn_slots: Vec<(usize, u32)>,
    /// Parameters the body reads from temporaries (bound there by the call).
    pub(crate) params: Vec<(usize, u32)>,
    /// Frame slots the code (and the nodes it hands to the interpreter) uses: the first ones.
    pub(crate) frame_slots: usize,
    pub(crate) coverage: Coverage,
    /// Inline caches the code refers to (boxed: their addresses are baked into the code).
    #[allow(clippy::vec_box)]
    pub(crate) caches: Vec<Box<FieldCache>>,
}

/// A module error as text.
pub(crate) fn err(e: ModuleError) -> String {
    e.to_string()
}

/// The address of an IR node, baked into code.
fn addr<T>(x: &T) -> i64 {
    std::ptr::from_ref(x) as usize as i64
}

impl Compiler<JITModule> {
    pub(crate) fn new() -> Result<Compiler<JITModule>, String> {
        let mut builder = JITBuilder::with_flags(
            &[("opt_level", "speed"), ("enable_verifier", "false")],
            cranelift_module::default_libcall_names(),
        )
        .map_err(err)?;
        for hlp in ALL {
            let (name, ptr, ..) = hlp.def();
            builder.symbol(name, ptr);
        }
        let mut module = JITModule::new(builder);
        let mut helpers = Vec::with_capacity(HELPER_COUNT);
        for hlp in ALL {
            let (name, _, params, results) = hlp.def();
            let mut sig = module.make_signature();
            sig.params
                .extend(params.chars().map(|c| AbiParam::new(ty(c))));
            sig.returns
                .extend(results.chars().map(|c| AbiParam::new(ty(c))));
            helpers.push(
                module
                    .declare_function(name, Linkage::Import, &sig)
                    .map_err(err)?,
            );
        }
        let body_sig = body_signature(&module, 4);
        Ok(Compiler {
            ctx: module.make_context(),
            fctx: FunctionBuilderContext::new(),
            module,
            helpers,
            body_sig,
            legacy: false,
            pre5: false,
        })
    }

    /// Compiles the body of function `fi`.
    pub(crate) fn compile(
        &mut self,
        prog: &Program,
        fi: FuncIdx,
        facts: &Facts,
    ) -> Result<Layout, String> {
        self.compile_as(prog, fi, facts, &format!("ls_body_{fi}"), None)
    }
}

/// The signature of a compiled body: `params` pointer-sized parameters, an `i32` result.
fn body_signature(module: &dyn Module, params: usize) -> Signature {
    let mut sig = module.make_signature();
    for _ in 0..params {
        sig.params.push(AbiParam::new(types::I64));
    }
    sig.returns.push(AbiParam::new(types::I32));
    sig
}

impl Compiler<ObjectModule> {
    /// An object file for the host (native ISA and features), position-independent.
    pub(crate) fn object(name: &str) -> Result<Compiler<ObjectModule>, String> {
        let isa = native_isa(true)?;
        let builder = ObjectBuilder::new(isa, name, cranelift_module::default_libcall_names())
            .map_err(err)?;
        let module = ObjectModule::new(builder);
        let body_sig = body_signature(&module, 5);
        Ok(Compiler {
            ctx: module.make_context(),
            fctx: FunctionBuilderContext::new(),
            module,
            helpers: Vec::new(),
            body_sig,
            legacy: false,
            pre5: false,
        })
    }

    /// Compiles the body of function `fi` as the exported function `symbol`, reaching the
    /// helpers and the program through the table (`refs`).
    pub(crate) fn compile_aot(
        &mut self,
        prog: &Program,
        fi: FuncIdx,
        facts: &Facts,
        symbol: &str,
        refs: &mut AotRefs,
    ) -> Result<Layout, String> {
        let layout = self.compile_as(prog, fi, facts, symbol, Some(refs))?;
        match refs.missing.take() {
            Some(kind) => Err(format!(
                "function {fi}: a {kind:?} node the code refers to is not indexed"
            )),
            None => Ok(layout),
        }
    }
}

/// The host's ISA with the native features, the code generator's settings and
/// position-independent code when `pic`.
pub(crate) fn native_isa(
    pic: bool,
) -> Result<std::sync::Arc<dyn cranelift_codegen::isa::TargetIsa>, String> {
    use cranelift_codegen::settings::{self, Configurable};
    let mut flags = settings::builder();
    for (k, v) in [
        ("opt_level", "speed"),
        ("enable_verifier", "false"),
        ("is_pic", if pic { "true" } else { "false" }),
    ] {
        flags.set(k, v).map_err(|e| e.to_string())?;
    }
    let isa = cranelift_native::builder().map_err(str::to_owned)?;
    isa.finish(settings::Flags::new(flags))
        .map_err(|e| e.to_string())
}

impl<M: Module> Compiler<M> {
    fn compile_as(
        &mut self,
        prog: &Program,
        fi: FuncIdx,
        facts: &Facts,
        symbol: &str,
        aot: Option<&mut AotRefs>,
    ) -> Result<Layout, String> {
        let linkage = if aot.is_some() {
            Linkage::Export
        } else {
            Linkage::Local
        };
        let id = self
            .module
            .declare_function(symbol, linkage, &self.body_sig)
            .map_err(err)?;
        self.ctx.func.signature = self.body_sig.clone();
        self.ctx.func.name = UserFuncName::user(0, id.as_u32());
        let cfg = self.module.target_config();
        let layout = {
            let b = FunctionBuilder::new(&mut self.ctx.func, &mut self.fctx);
            let mut g = Gen::new(b, &mut self.module, &self.helpers, prog, facts, aot);
            g.legacy = self.legacy;
            g.pre5 = self.pre5;
            g.function(fi);
            let layout = Layout {
                id,
                temps: g.max_top,
                iters: g.iters,
                dyn_slots: g.dyn_slots(),
                params: std::mem::take(&mut g.params),
                frame_slots: g.frame_slots(),
                coverage: g.cov,
                caches: std::mem::take(&mut g.caches),
            };
            g.b.seal_all_blocks();
            g.b.finalize(cfg);
            layout
        };
        self.module
            .define_function(id, &mut self.ctx)
            .map_err(err)?;
        self.module.clear_context(&mut self.ctx);
        Ok(layout)
    }
}

/// A compiled expression's value.
#[derive(Clone, Copy)]
enum CV {
    /// A static integer (`i64`).
    I(Value),
    /// A static real (`f64`).
    F(Value),
    /// A static boolean (`i8`, 0 or 1).
    B(Value),
    /// A dynamic value: tag (`i32`) and bits (`i64`); the value is in temporary `temp` when
    /// the tag is `TAG_REF`, or whatever the tag when `full`.
    D {
        tag: Value,
        bits: Value,
        temp: u32,
        full: bool,
    },
}

/// The key of an element read: a static integer, or a value (its non-scalar value in the
/// temporary).
#[derive(Clone, Copy)]
enum IndexKey {
    Int(Value),
    Value(CV, u32),
}

/// Where a frame slot lives in compiled code.
#[derive(Clone, Copy)]
enum Rep {
    /// In the interpreter's frame.
    Frame,
    /// A static scalar in a variable.
    Native(Variable, Kind),
    /// Dynamic: tag and bits variables, non-scalar value in temporary `temp`.
    Dyn(Variable, Variable, u32),
}

/// A temporary held while a construct runs (dropped at its end or when leaving it), with the
/// tag of its value when only a non-scalar needs dropping.
type Held = (u32, Option<Value>);

/// A loop being compiled.
struct Loop {
    brk: Block,
    cont: Block,
    held: usize,
}

/// The translation state of one body.
struct Gen<'a, 'b> {
    b: FunctionBuilder<'b>,
    module: &'a mut dyn Module,
    helpers: &'a [FuncId],
    refs: [Option<FuncRef>; HELPER_COUNT],
    /// Ahead of time: the program references, the table (fourth parameter) and the helper
    /// signatures imported so far.
    aot: Option<&'a mut AotRefs>,
    table: Option<Value>,
    sigs: [Option<SigRef>; HELPER_COUNT],
    prog: &'a Program,
    facts: &'a Facts,
    reps: Vec<Rep>,
    body: Value,
    ctr: Value,
    lim: Value,
    out: Value,
    line: Variable,
    line_dirty: bool,
    top: u32,
    max_top: u32,
    iters: u32,
    held: Vec<Held>,
    loops: Vec<Loop>,
    err_block: Block,
    ret_block: Block,
    end_block: Block,
    cov: Coverage,
    #[allow(clippy::vec_box)]
    caches: Vec<Box<FieldCache>>,
    /// The body's context ([`native::NativeCtx`]).
    nctx: Value,
    /// The runtime's layout, when code may work on values in place.
    lay: Option<RtLayout>,
    /// Parameters the backend moves into temporaries before the body runs.
    params: Vec<(usize, u32)>,
    /// A program of version 2 or 3.
    legacy: bool,
    /// A program of version 4 or less.
    pre5: bool,
}

fn cl_type(k: Kind) -> types::Type {
    match k {
        Kind::Real => types::F64,
        Kind::Bool => types::I8,
        _ => types::I64,
    }
}

impl<'a, 'b> Gen<'a, 'b> {
    fn new(
        mut b: FunctionBuilder<'b>,
        module: &'a mut dyn Module,
        helpers: &'a [FuncId],
        prog: &'a Program,
        facts: &'a Facts,
        aot: Option<&'a mut AotRefs>,
    ) -> Self {
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        b.seal_block(entry);
        let params = b.block_params(entry).to_vec();
        let ss = b.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 32, 3));
        let out = b.ins().stack_addr(types::I64, ss, 0);
        let line = b.declare_var(types::I64);
        let zero = b.ins().iconst(types::I64, 0);
        b.def_var(line, zero);
        let err_block = b.create_block();
        let ret_block = b.create_block();
        let end_block = b.create_block();
        b.set_cold_block(err_block);
        let table = aot.as_ref().map(|_| params[4]);
        Gen {
            b,
            module,
            helpers,
            refs: [None; HELPER_COUNT],
            aot,
            table,
            sigs: [None; HELPER_COUNT],
            prog,
            facts,
            reps: Vec::new(),
            body: params[0],
            ctr: params[1],
            lim: params[2],
            out,
            line,
            line_dirty: false,
            top: 0,
            max_top: 0,
            iters: 0,
            held: Vec::new(),
            loops: Vec::new(),
            err_block,
            ret_block,
            end_block,
            cov: Coverage::default(),
            caches: Vec::new(),
            nctx: params[3],
            lay: native::layout().copied(),
            params: Vec::new(),
            legacy: false,
            pre5: false,
        }
    }

    /// The frame slots the code uses: up to the last one it leaves in the frame (all of them
    /// without the runtime layout: parameters and dynamic slots then go through the frame).
    fn frame_slots(&self) -> usize {
        if self.lay.is_none() {
            return self.reps.len();
        }
        self.reps
            .iter()
            .rposition(|r| matches!(r, Rep::Frame))
            .map_or(0, |i| i + 1)
    }

    fn dyn_slots(&self) -> Vec<(usize, u32)> {
        self.reps
            .iter()
            .enumerate()
            .filter_map(|(s, r)| match r {
                Rep::Dyn(_, _, t) => Some((s, *t)),
                _ => None,
            })
            .collect()
    }

    // -----------------------------------------------------------------------------------------
    // Plumbing

    fn kind(&self, e: &Expr) -> Kind {
        analysis::kind(e, &self.facts.slots, self.prog)
    }

    fn rep(&self, slot: usize) -> Rep {
        self.reps.get(slot).copied().unwrap_or(Rep::Frame)
    }

    fn native(&self, slot: usize) -> Option<(Variable, Kind)> {
        match self.rep(slot) {
            Rep::Native(v, k) => Some((v, k)),
            _ => None,
        }
    }

    fn func_ref(&mut self, hlp: H) -> FuncRef {
        if let Some(r) = self.refs[hlp as usize] {
            return r;
        }
        let r = self
            .module
            .declare_func_in_func(self.helpers[hlp as usize], self.b.func);
        self.refs[hlp as usize] = Some(r);
        r
    }

    fn flush_line(&mut self) {
        if self.line_dirty {
            self.line_dirty = false;
            let l = self.b.use_var(self.line);
            if let Some(lay) = self.lay {
                // In place: the last position of the frames' stack (none: nothing to set).
                let (len, top) = self.top_position(lay);
                let some = self.b.ins().icmp_imm_s(IntCC::NotEqual, len, 0);
                self.when(some, |g| {
                    let v = if lay.pos_file_low {
                        g.b.ins().rotl_imm_s(l, 32)
                    } else {
                        l
                    };
                    g.b.ins().store(MemFlagsData::trusted(), v, top, 0);
                });
                self.line_dirty = false;
                return;
            }
            let body = self.body;
            self.raw_call(H::Line, &[body, l]);
        }
    }

    /// The length of the frames' positions and the address of the last one.
    fn top_position(&mut self, lay: RtLayout) -> (Value, Value) {
        let flags = MemFlagsData::trusted();
        let lines = self.ctx_word(native::CTX_LINES);
        let len = self.b.ins().load(types::I64, flags, lines, lay.vec_len);
        let buf = self.b.ins().load(types::I64, flags, lines, lay.vec_ptr);
        let off = self.b.ins().imul_imm_s(len, 8);
        let end = self.b.ins().iadd(buf, off);
        (len, self.b.ins().iadd_imm_s(end, -8))
    }

    /// The running body's position as last recorded (packed file and line).
    fn get_line(&mut self) -> Value {
        let Some(lay) = self.lay else {
            let body = self.body;
            return self.raw_call(H::GetLine, &[body]).expect("line");
        };
        let (len, top) = self.top_position(lay);
        let some = self.b.ins().icmp_imm_s(IntCC::NotEqual, len, 0);
        let safe = self.b.ins().select(some, top, self.nctx);
        let w = self
            .b
            .ins()
            .load(types::I64, MemFlagsData::trusted(), safe, 0);
        let w = if lay.pos_file_low {
            self.b.ins().rotl_imm_s(w, 32)
        } else {
            w
        };
        let zero = self.iconst(0);
        self.b.ins().select(some, w, zero)
    }

    fn raw_call(&mut self, hlp: H, args: &[Value]) -> Option<Value> {
        let inst = match self.table {
            None => {
                let r = self.func_ref(hlp);
                self.b.ins().call(r, args)
            }
            Some(table) => {
                let sig = self.sig_ref(hlp);
                let f = self.table_load(table, hlp as usize);
                self.b.ins().call_indirect(sig, f, args)
            }
        };
        self.b.inst_results(inst).first().copied()
    }

    /// The imported signature of a helper (ahead-of-time code calls helpers indirectly).
    fn sig_ref(&mut self, hlp: H) -> SigRef {
        if let Some(r) = self.sigs[hlp as usize] {
            return r;
        }
        let (_, _, params, results) = hlp.def();
        let mut sig = self.module.make_signature();
        sig.params
            .extend(params.chars().map(|c| AbiParam::new(ty(c))));
        sig.returns
            .extend(results.chars().map(|c| AbiParam::new(ty(c))));
        let r = self.b.import_signature(sig);
        self.sigs[hlp as usize] = Some(r);
        r
    }

    /// Entry `i` of the ahead-of-time table (helpers first, then the program references).
    fn table_load(&mut self, table: Value, i: usize) -> Value {
        let flags = MemFlagsData::trusted().with_readonly(true);
        self.b.ins().load(types::I64, flags, table, (8 * i) as i32)
    }

    /// The address of an IR node of kind `kind` (`a`: its address in the program being
    /// compiled) as compiled code sees it: a constant for the JIT, a table entry ahead of
    /// time.
    fn node_value(&mut self, kind: NodeKind, a: i64) -> Value {
        let Some(table) = self.table else {
            return self.iconst(a);
        };
        let aot = self.aot.as_deref_mut().expect("ahead-of-time references");
        let Some(&ordinal) = aot.index.get(&(kind, a as usize)) else {
            aot.missing = Some(kind);
            return self.iconst(0);
        };
        let slot = aot.slot(Ref::Node(kind, ordinal));
        self.table_load(table, HELPER_COUNT + slot as usize)
    }

    /// A new inline cache for a member read: its address (JIT, `cache` kept alive with the
    /// code) or a table entry the loader allocates (ahead of time).
    fn cache_value(&mut self) -> Value {
        let Some(table) = self.table else {
            let cache = Box::new(FieldCache::new());
            let c = addr(&*cache);
            self.caches.push(cache);
            return self.iconst(c);
        };
        let aot = self.aot.as_deref_mut().expect("ahead-of-time references");
        let slot = aot.slot(Ref::Cache);
        self.table_load(table, HELPER_COUNT + slot as usize)
    }

    fn iconst(&mut self, v: i64) -> Value {
        self.b.ins().iconst(types::I64, v)
    }

    /// Calls a helper: the body, `args` (values), then the out pointer if it takes it.
    fn call_vals(&mut self, hlp: H, args: &[Value]) -> Option<Value> {
        if hlp.needs_line() {
            self.flush_line();
        }
        let mut vals = vec![self.body];
        vals.extend_from_slice(args);
        if hlp.takes_out() {
            vals.push(self.out);
        }
        self.raw_call(hlp, &vals)
    }

    /// [`Gen::call_vals`] with constant integer arguments (the first one is the address of
    /// an IR node for the helpers that take one, [`H::node`]).
    fn call(&mut self, hlp: H, args: &[i64]) -> Option<Value> {
        let node = hlp.node();
        let vals: Vec<Value> = args
            .iter()
            .enumerate()
            .map(|(i, &a)| match node {
                Some(kind) if i == 0 => self.node_value(kind, a),
                _ => self.iconst(a),
            })
            .collect();
        self.call_vals(hlp, &vals)
    }

    fn out_load(&mut self, i: i32) -> Value {
        self.b
            .ins()
            .load(types::I64, MemFlagsData::trusted(), self.out, 8 * i)
    }

    /// Branches to the error exit when `status` is non-zero.
    fn check(&mut self, status: Value) {
        let ok = self.b.create_block();
        self.b.ins().brif(status, self.err_block, &[], ok, &[]);
        self.b.switch_to_block(ok);
        self.b.seal_block(ok);
    }

    /// A fallible helper returning a status.
    fn checked(&mut self, hlp: H, args: &[i64]) {
        self.cov.helper += 1;
        if let Some(s) = self.call(hlp, args) {
            self.check(s);
        }
    }

    /// A helper producing a value into temporary `dst`: its tag and bits.
    fn tagged(&mut self, hlp: H, args: &[i64], dst: u32) -> CV {
        self.cov.helper += 1;
        let status = self.call(hlp, args).expect("status");
        self.tagged_result(status, dst)
    }

    /// The value a helper producing a value into temporary `dst` stored there, once its
    /// status is checked: read in place (`TAG_NULL` for no temporary), else through
    /// [`H::Peek`].
    fn tagged_result(&mut self, status: Value, dst: u32) -> CV {
        let err = self.b.ins().icmp_imm_s(IntCC::Equal, status, TAG_ERR);
        self.check(err);
        let (tag, bits) = self.peek_temp(dst);
        CV::D {
            tag,
            bits,
            temp: dst,
            full: true,
        }
    }

    /// The tag and bits of the value in temporary `t`.
    fn peek_temp(&mut self, t: u32) -> (Value, Value) {
        if t == NO_TEMP {
            let tag = self.tag_const(TAG_NULL);
            return (tag, self.iconst(0));
        }
        if self.lay.is_some() {
            let ta = self.temp_addr_of(t);
            let d = self.tag_at(ta);
            let w = self
                .b
                .ins()
                .load(types::I64, MemFlagsData::trusted(), ta, native::PAYLOAD);
            return self.tag_bits(d, w);
        }
        let tag = self.call(H::Peek, &[i64::from(t)]).expect("tag");
        (tag, self.out_load(0))
    }

    /// The object operand of a member or element read: `this` and non-scalar values of
    /// dynamic slots are read in place, anything else is evaluated into a temporary.
    fn operand(&mut self, x: &Expr) -> (Value, Value) {
        // `Required(local)`: a non-scalar is never null, anything else is checked.
        let (x, required) = match x {
            Expr::Required(inner) if matches!(**inner, Expr::Local(_)) => (&**inner, Some(x)),
            _ => (x, None),
        };
        match x {
            Expr::This if required.is_none() => (self.iconst(2), self.iconst(0)),
            Expr::Local(s) if matches!(self.rep(*s), Rep::Dyn(..)) => {
                let Rep::Dyn(tv, bv, st) = self.rep(*s) else {
                    unreachable!("dynamic slot");
                };
                let t = self.alloc(1);
                let tag = self.b.use_var(tv);
                let bits = self.b.use_var(bv);
                let is_ref = self.is_tag(tag, TAG_REF);
                let not_ref = self.b.ins().bxor_imm_s(is_ref, 1);
                self.when(not_ref, |g| {
                    g.n_box(t, tag, bits);
                    if let Some(req) = required {
                        g.tagged(H::Post1, &[addr(req), i64::from(t), i64::from(t)], t);
                    }
                });
                let one = self.iconst(1);
                let zero = self.iconst(0);
                let code = self.b.ins().select(is_ref, one, zero);
                let a = self.iconst(i64::from(st));
                let b = self.iconst(i64::from(t));
                let idx = self.b.ins().select(is_ref, a, b);
                (code, idx)
            }
            _ => {
                let t = self.alloc(1);
                self.value(required.unwrap_or(x), t);
                (self.iconst(0), self.iconst(i64::from(t)))
            }
        }
    }

    /// A helper answering a question (0/1, 2 for an error): the answer as an `i8`.
    fn answer(&mut self, hlp: H, args: &[i64]) -> Value {
        self.cov.helper += 1;
        let r = self.call(hlp, args).expect("answer");
        self.answer_of(r)
    }

    fn answer_of(&mut self, r: Value) -> Value {
        let err = self.b.ins().icmp_imm_s(IntCC::Equal, r, 2);
        self.check(err);
        self.b.ins().ireduce(types::I8, r)
    }

    fn alloc(&mut self, n: u32) -> u32 {
        let t = self.top;
        self.top += n;
        self.max_top = self.max_top.max(self.top);
        t
    }

    /// Continues in a fresh block after an unconditional jump (code that follows is dead).
    fn dead(&mut self) {
        let blk = self.b.create_block();
        self.b.switch_to_block(blk);
        self.b.seal_block(blk);
    }

    fn jump(&mut self, to: Block) {
        self.b.ins().jump(to, &[]);
    }

    /// Switches to a block several paths reach.
    fn join(&mut self, blk: Block) {
        self.b.switch_to_block(blk);
        self.line_dirty = true;
    }

    /// Starts a block reached by a single branch.
    fn enter(&mut self, blk: Block) {
        self.b.switch_to_block(blk);
        self.b.seal_block(blk);
    }

    /// Calls `f` only when `cond` holds.
    fn when(&mut self, cond: Value, f: impl FnOnce(&mut Self)) {
        let yes = self.b.create_block();
        let merge = self.b.create_block();
        self.b.ins().brif(cond, yes, &[], merge, &[]);
        let dirty = self.line_dirty;
        self.enter(yes);
        f(self);
        self.jump(merge);
        self.enter(merge);
        self.line_dirty |= dirty;
    }

    /// The checked charge `C(n)`: add, then fail if the counter reached the limit.
    fn charge(&mut self, n: i64) {
        self.cov.native += 1;
        let n = n.min(i64::from(i32::MAX));
        let flags = MemFlagsData::trusted();
        let c = self.b.ins().load(types::I64, flags, self.ctr, 0);
        let c2 = self.b.ins().iadd_imm_s(c, n);
        self.b.ins().store(flags, c2, self.ctr, 0);
        let lim = self.b.ins().load(types::I64, flags, self.lim, 0);
        let over = self.b.ins().icmp(IntCC::SignedGreaterThanOrEqual, c2, lim);
        self.fail_if(over, 0);
    }

    /// Fails with native error `code` (0 operations, 1 division by zero) when `cond`.
    fn fail_if(&mut self, cond: Value, code: i64) {
        let cold = self.b.create_block();
        let ok = self.b.create_block();
        self.b.set_cold_block(cold);
        self.b.ins().brif(cond, cold, &[], ok, &[]);
        self.enter(cold);
        let packed = if self.line_dirty {
            self.b.use_var(self.line)
        } else {
            self.iconst(0)
        };
        let code = self.iconst(code);
        let body = self.body;
        self.raw_call(H::Fail, &[body, packed, code]);
        self.jump(self.err_block);
        self.enter(ok);
    }

    // -----------------------------------------------------------------------------------------
    // Dynamic values

    fn tag_const(&mut self, tag: i32) -> Value {
        self.b.ins().iconst(types::I32, i64::from(tag))
    }

    fn is_tag(&mut self, tag: Value, t: i32) -> Value {
        self.b.ins().icmp_imm_s(IntCC::Equal, tag, i64::from(t))
    }

    fn f64_of_bits(&mut self, bits: Value) -> Value {
        self.b.ins().bitcast(types::F64, MemFlagsData::new(), bits)
    }

    fn bits_of_f64(&mut self, f: Value) -> Value {
        self.b.ins().bitcast(types::I64, MemFlagsData::new(), f)
    }

    /// The tag and bits of a value, its non-scalar value moved into `dst` when it is not
    /// there.
    fn dyn_parts(&mut self, cv: CV, dst: u32) -> (Value, Value) {
        match cv {
            CV::I(v) => (self.tag_const(TAG_INT), v),
            CV::F(v) => {
                let bits = self.bits_of_f64(v);
                (self.tag_const(TAG_REAL), bits)
            }
            CV::B(v) => {
                let bits = self.b.ins().uextend(types::I64, v);
                (self.tag_const(TAG_BOOL), bits)
            }
            CV::D {
                tag, bits, temp, ..
            } => {
                if temp != dst {
                    let r = self.is_tag(tag, TAG_REF);
                    self.when(r, |g| {
                        g.n_mov(temp, dst);
                    });
                }
                (tag, bits)
            }
        }
    }

    /// Puts the value into temporary `dst` (for a helper to take it).
    fn materialize(&mut self, cv: CV, dst: u32) {
        if dst == NO_TEMP {
            return;
        }
        match cv {
            CV::I(v) => {
                let t = self.tag_const(TAG_INT);
                self.n_box(dst, t, v);
            }
            CV::F(v) => {
                let t = self.tag_const(TAG_REAL);
                let bits = self.bits_of_f64(v);
                self.n_box(dst, t, bits);
            }
            CV::B(v) => {
                let t = self.tag_const(TAG_BOOL);
                let bits = self.b.ins().uextend(types::I64, v);
                self.n_box(dst, t, bits);
            }
            CV::D {
                tag,
                bits,
                temp,
                full,
            } => {
                if full {
                    self.n_mov(temp, dst);
                    return;
                }
                let r = self.is_tag(tag, TAG_REF);
                let yes = self.b.create_block();
                let no = self.b.create_block();
                let merge = self.b.create_block();
                self.b.ins().brif(r, yes, &[], no, &[]);
                self.enter(yes);
                self.n_mov(temp, dst);
                self.jump(merge);
                self.enter(no);
                self.n_box(dst, tag, bits);
                self.jump(merge);
                self.enter(merge);
            }
        }
    }

    /// A dynamic value known to have kind `k`, as a static scalar.
    fn unbox(&mut self, cv: CV, k: Kind) -> Value {
        match cv {
            CV::I(v) | CV::F(v) | CV::B(v) => v,
            CV::D { bits, .. } => match k {
                Kind::Int => bits,
                Kind::Real => self.f64_of_bits(bits),
                _ => self.b.ins().icmp_imm_s(IntCC::NotEqual, bits, 0),
            },
        }
    }

    /// Truthiness (`i8`); a non-scalar value stays in its temporary.
    fn truth(&mut self, cv: CV) -> Value {
        match cv {
            CV::I(v) => self.b.ins().icmp_imm_s(IntCC::NotEqual, v, 0),
            CV::F(v) => {
                let z = self.b.ins().f64const(0.0);
                self.b.ins().fcmp(FloatCC::NotEqual, v, z)
            }
            CV::B(v) => v,
            CV::D {
                tag, bits, temp, ..
            } => {
                let r = self.b.declare_var(types::I8);
                let is_ref = self.is_tag(tag, TAG_REF);
                let yes = self.b.create_block();
                let no = self.b.create_block();
                let merge = self.b.create_block();
                self.b.ins().brif(is_ref, yes, &[], no, &[]);
                self.enter(yes);
                let w = self.call(H::Truthy, &[i64::from(temp)]).expect("truthy");
                let x = self.b.ins().ireduce(types::I8, w);
                self.b.def_var(r, x);
                self.jump(merge);
                self.enter(no);
                let f = self.f64_of_bits(bits);
                let z = self.b.ins().f64const(0.0);
                let tf = self.b.ins().fcmp(FloatCC::NotEqual, f, z);
                let ti = self.b.ins().icmp_imm_s(IntCC::NotEqual, bits, 0);
                let is_real = self.is_tag(tag, TAG_REAL);
                let x = self.b.ins().select(is_real, tf, ti);
                self.b.def_var(r, x);
                self.jump(merge);
                self.enter(merge);
                self.b.use_var(r)
            }
        }
    }

    /// The tag of a value (constant for static scalars).
    fn tag_of(&mut self, cv: CV) -> Value {
        match cv {
            CV::I(_) => self.tag_const(TAG_INT),
            CV::F(_) => self.tag_const(TAG_REAL),
            CV::B(_) => self.tag_const(TAG_BOOL),
            CV::D { tag, .. } => tag,
        }
    }

    /// Whether the value is an integer or a real (`i8`).
    fn is_num(&mut self, cv: CV) -> Value {
        match cv {
            CV::I(_) | CV::F(_) => self.b.ins().iconst(types::I8, 1),
            CV::B(_) => self.b.ins().iconst(types::I8, 0),
            CV::D { tag, .. } => {
                let i = self.is_tag(tag, TAG_INT);
                let r = self.is_tag(tag, TAG_REAL);
                self.b.ins().bor(i, r)
            }
        }
    }

    fn is_int(&mut self, cv: CV) -> Value {
        match cv {
            CV::I(_) => self.b.ins().iconst(types::I8, 1),
            CV::F(_) | CV::B(_) => self.b.ins().iconst(types::I8, 0),
            CV::D { tag, .. } => self.is_tag(tag, TAG_INT),
        }
    }

    /// The integer bits of a value known to be an integer.
    fn int_bits(&mut self, cv: CV) -> Value {
        match cv {
            CV::I(v) => v,
            CV::D { bits, .. } => bits,
            CV::F(v) => self.b.ins().fcvt_to_sint_sat(types::I64, v),
            CV::B(v) => self.b.ins().uextend(types::I64, v),
        }
    }

    /// The real value of a value known to be an integer or a real.
    fn real_of(&mut self, cv: CV) -> Value {
        match cv {
            CV::I(v) => self.b.ins().fcvt_from_sint(types::F64, v),
            CV::F(v) => v,
            CV::B(v) => {
                let i = self.b.ins().uextend(types::I64, v);
                self.b.ins().fcvt_from_sint(types::F64, i)
            }
            CV::D { tag, bits, .. } => {
                let fi = self.b.ins().fcvt_from_sint(types::F64, bits);
                let fr = self.f64_of_bits(bits);
                let is_int = self.is_tag(tag, TAG_INT);
                self.b.ins().select(is_int, fi, fr)
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Values in place (the runtime's layout, `crate::native`)

    /// A word of the body's context.
    fn ctx_word(&mut self, off: i32) -> Value {
        let flags = MemFlagsData::trusted().with_readonly(true);
        self.b.ins().load(types::I64, flags, self.nctx, off)
    }

    /// The address of the temporary whose index is `t` (a run-time value).
    fn temp_addr(&mut self, t: Value) -> Value {
        let base = self.ctx_word(native::CTX_TEMPS);
        let off = self.b.ins().imul_imm_s(t, native::VALUE_SIZE);
        self.b.ins().iadd(base, off)
    }

    /// The address of temporary `t`.
    fn temp_addr_of(&mut self, t: u32) -> Value {
        let base = self.ctx_word(native::CTX_TEMPS);
        self.b
            .ins()
            .iadd_imm_s(base, i64::from(t) * native::VALUE_SIZE)
    }

    /// The constant an `i64` value was made from, if any.
    fn const_of(&self, v: Value) -> Option<i64> {
        let inst = self.b.func.dfg.value_def(v).inst()?;
        match self.b.func.dfg.insts[inst] {
            InstructionData::UnaryImm {
                opcode: Opcode::Iconst,
                imm,
            } => Some(imm.bits()),
            _ => None,
        }
    }

    /// The address of the value of an operand (`code` and `idx` of [`Gen::operand`]): `this`
    /// or a temporary.
    fn operand_addr(&mut self, code: Value, idx: Value) -> Value {
        match self.const_of(code) {
            Some(2) => self.ctx_word(native::CTX_THIS),
            Some(_) => self.temp_addr(idx),
            None => {
                let t = self.temp_addr(idx);
                let this = self.ctx_word(native::CTX_THIS);
                let is_this = self.b.ins().icmp_imm_s(IntCC::Equal, code, 2);
                self.b.ins().select(is_this, this, t)
            }
        }
    }

    /// The tag byte of the value at `addr`, as an `i64`.
    fn tag_at(&mut self, addr: Value) -> Value {
        self.b
            .ins()
            .uload8(types::I64, MemFlagsData::trusted(), addr, 0)
    }

    /// Adds one to the strong count of a value (tag `d`, payload words `w1`, `w2`) when it
    /// holds a reference, as cloning it does.
    fn rc_inc(&mut self, lay: RtLayout, d: Value, w1: Value, w2: Value) {
        let is_ref = self
            .b
            .ins()
            .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, d, 4);
        self.when(is_ref, |g| {
            let p = if lay.str_rc == 0 {
                w1
            } else {
                let is_str =
                    g.b.ins()
                        .icmp_imm_s(IntCC::Equal, d, i64::from(LsValue::TAG_STR));
                g.b.ins().select(is_str, w2, w1)
            };
            let flags = MemFlagsData::trusted();
            let c = g.b.ins().load(types::I64, flags, p, lay.rc_strong);
            let c1 = g.b.ins().iadd_imm_s(c, 1);
            g.b.ins().store(flags, c1, p, lay.rc_strong);
        });
    }

    /// The `TAG_*` and bits of a value of tag byte `d` and first payload word `w1` (what
    /// `Body::peek` reports).
    fn tag_bits(&mut self, d: Value, w1: Value) -> (Value, Value) {
        let four = self.iconst(i64::from(TAG_REF));
        let small = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, d, 4);
        let t64 = self.b.ins().select(small, d, four);
        let tag = self.b.ins().ireduce(types::I32, t64);
        let d2 = self.b.ins().iadd_imm_s(d, -2);
        let is_num = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, d2, 2);
        let is_bool = self.b.ins().icmp_imm_s(IntCC::Equal, d, 1);
        let byte = self.b.ins().band_imm_s(w1, 0xff);
        let zero = self.iconst(0);
        let x = self.b.ins().select(is_bool, byte, zero);
        let bits = self.b.ins().select(is_num, w1, x);
        (tag, bits)
    }

    /// Clones the value at `src` into temporary `dst` (dropping what it held): the copy's tag
    /// and bits.
    fn copy_into(&mut self, lay: RtLayout, src: Value, dst: u32) -> (Value, Value) {
        let flags = MemFlagsData::trusted();
        let w0 = self.b.ins().load(types::I64, flags, src, 0);
        let w1 = self.b.ins().load(types::I64, flags, src, native::PAYLOAD);
        let w2 = self
            .b
            .ins()
            .load(types::I64, flags, src, native::PAYLOAD + 8);
        let d = self.b.ins().band_imm_s(w0, 0xff);
        self.rc_inc(lay, d, w1, w2);
        let da = self.temp_addr_of(dst);
        let dv = self.iconst(i64::from(dst));
        self.release(lay, da, dv);
        self.b.ins().store(flags, w0, da, 0);
        self.b.ins().store(flags, w1, da, native::PAYLOAD);
        self.b.ins().store(flags, w2, da, native::PAYLOAD + 8);
        self.tag_bits(d, w1)
    }

    /// The `Rc` allocation of a value holding a reference (tag `d`, payload words `w1`,
    /// `w2`).
    fn rc_of(&mut self, lay: RtLayout, d: Value, w1: Value, w2: Value) -> Value {
        if lay.str_rc == 0 {
            return w1;
        }
        let is_str = self
            .b
            .ins()
            .icmp_imm_s(IntCC::Equal, d, i64::from(LsValue::TAG_STR));
        self.b.ins().select(is_str, w2, w1)
    }

    /// Drops the value of temporary `t` (a run-time index; address `ta`) when it holds a
    /// reference: one strong count less in place, or the helper for the last one (freed, its
    /// RAM given back; the temporary is then null). The caller overwrites the temporary.
    fn release(&mut self, lay: RtLayout, ta: Value, t: Value) {
        let d = self.tag_at(ta);
        let is_ref = self
            .b
            .ins()
            .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, d, 4);
        self.when(is_ref, |g| {
            let flags = MemFlagsData::trusted();
            let w1 = g.b.ins().load(types::I64, flags, ta, native::PAYLOAD);
            let w2 = g.b.ins().load(types::I64, flags, ta, native::PAYLOAD + 8);
            let p = g.rc_of(lay, d, w1, w2);
            let c = g.b.ins().load(types::I64, flags, p, lay.rc_strong);
            let last = g.b.ins().icmp_imm_s(IntCC::Equal, c, 1);
            let yes = g.b.create_block();
            let no = g.b.create_block();
            let merge = g.b.create_block();
            // Freeing is the rare case: out of the straight-line code.
            g.b.set_cold_block(yes);
            g.b.ins().brif(last, yes, &[], no, &[]);
            g.enter(yes);
            g.call_vals(H::Drop, &[t]);
            g.jump(merge);
            g.enter(no);
            let c1 = g.b.ins().iadd_imm_s(c, -1);
            g.b.ins().store(flags, c1, p, lay.rc_strong);
            g.jump(merge);
            g.enter(merge);
        });
    }

    /// Drops temporary `t` (left null).
    fn n_drop(&mut self, t: u32) {
        let Some(lay) = self.lay else {
            self.call(H::Drop, &[i64::from(t)]);
            return;
        };
        let ta = self.temp_addr_of(t);
        let tv = self.iconst(i64::from(t));
        self.release(lay, ta, tv);
        let z = self.b.ins().iconst(types::I8, 0);
        self.b.ins().store(MemFlagsData::trusted(), z, ta, 0);
    }

    /// Stores a scalar or null (`tag` an `i32` `TAG_NULL` … `TAG_REAL`, its bits) into
    /// temporary `dst`, dropping what it held.
    fn n_box(&mut self, dst: u32, tag: Value, bits: Value) {
        let Some(lay) = self.lay else {
            let d = self.iconst(i64::from(dst));
            self.call_vals(H::BoxDyn, &[d, tag, bits]);
            return;
        };
        let da = self.temp_addr_of(dst);
        let dv = self.iconst(i64::from(dst));
        self.release(lay, da, dv);
        let flags = MemFlagsData::trusted();
        let t8 = self.b.ins().ireduce(types::I8, tag);
        self.b.ins().store(flags, t8, da, 0);
        self.b.ins().store(flags, bits, da, native::PAYLOAD);
    }

    /// Moves temporary `src` into `dst` (`src` left null, what `dst` held dropped).
    fn n_mov(&mut self, src: u32, dst: u32) {
        if src == dst {
            return;
        }
        let Some(lay) = self.lay else {
            self.call(H::Mov, &[i64::from(src), i64::from(dst)]);
            return;
        };
        let flags = MemFlagsData::trusted();
        let sa = self.temp_addr_of(src);
        let w0 = self.b.ins().load(types::I64, flags, sa, 0);
        let w1 = self.b.ins().load(types::I64, flags, sa, native::PAYLOAD);
        let w2 = self
            .b
            .ins()
            .load(types::I64, flags, sa, native::PAYLOAD + 8);
        let z = self.b.ins().iconst(types::I8, 0);
        self.b.ins().store(flags, z, sa, 0);
        let da = self.temp_addr_of(dst);
        let dv = self.iconst(i64::from(dst));
        self.release(lay, da, dv);
        self.b.ins().store(flags, w0, da, 0);
        self.b.ins().store(flags, w1, da, native::PAYLOAD);
        self.b.ins().store(flags, w2, da, native::PAYLOAD + 8);
    }

    /// Stores the returned value, moved from temporary `t`: in place when the body holds
    /// none yet (it is null), else through the helper.
    fn n_ret(&mut self, t: u32) {
        if self.lay.is_none() {
            self.call(H::Ret, &[i64::from(t)]);
            return;
        }
        let flags = MemFlagsData::trusted();
        let ra = self.ctx_word(native::CTX_RET);
        let rt = self.tag_at(ra);
        let empty = self
            .b
            .ins()
            .icmp_imm_s(IntCC::Equal, rt, i64::from(LsValue::TAG_NULL));
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let merge = self.b.create_block();
        self.b.ins().brif(empty, fast, &[], slow, &[]);
        let dirty = self.line_dirty;
        self.enter(fast);
        let sa = self.temp_addr_of(t);
        let w0 = self.b.ins().load(types::I64, flags, sa, 0);
        let w1 = self.b.ins().load(types::I64, flags, sa, native::PAYLOAD);
        let w2 = self
            .b
            .ins()
            .load(types::I64, flags, sa, native::PAYLOAD + 8);
        let z = self.b.ins().iconst(types::I8, 0);
        self.b.ins().store(flags, z, sa, 0);
        self.b.ins().store(flags, w0, ra, 0);
        self.b.ins().store(flags, w1, ra, native::PAYLOAD);
        self.b.ins().store(flags, w2, ra, native::PAYLOAD + 8);
        self.jump(merge);
        self.enter(slow);
        self.line_dirty = dirty;
        self.call(H::Ret, &[i64::from(t)]);
        self.jump(merge);
        self.enter(merge);
        self.line_dirty |= dirty;
    }

    /// Copies temporary `src` into `dst` (what `dst` held dropped).
    fn n_clone(&mut self, src: u32, dst: u32) {
        let Some(lay) = self.lay else {
            self.call(H::Clone, &[i64::from(src), i64::from(dst)]);
            return;
        };
        let sa = self.temp_addr_of(src);
        self.copy_into(lay, sa, dst);
    }

    /// Drops the value of temporary `idx` (address `ta`), known to hold a thin `Rc` (an
    /// instance, an array): one strong count less in place, or the helper for the last one
    /// (the value is freed, its RAM given back); the temporary is left null.
    fn drop_rc_temp(&mut self, lay: RtLayout, ta: Value, idx: Value) {
        let flags = MemFlagsData::trusted();
        let p = self.b.ins().load(types::I64, flags, ta, native::PAYLOAD);
        let c = self.b.ins().load(types::I64, flags, p, lay.rc_strong);
        let last = self.b.ins().icmp_imm_s(IntCC::Equal, c, 1);
        let yes = self.b.create_block();
        let no = self.b.create_block();
        let merge = self.b.create_block();
        self.b.ins().brif(last, yes, &[], no, &[]);
        self.enter(yes);
        self.call_vals(H::Drop, &[idx]);
        self.jump(merge);
        self.enter(no);
        let c1 = self.b.ins().iadd_imm_s(c, -1);
        self.b.ins().store(flags, c1, p, lay.rc_strong);
        let z = self.b.ins().iconst(types::I8, 0);
        self.b.ins().store(flags, z, ta, 0);
        self.jump(merge);
        self.enter(merge);
    }

    /// Drops the operand (`code`, `idx`, at `oa`) when it was taken from a temporary (a
    /// thin `Rc` value).
    fn drop_operand(&mut self, lay: RtLayout, code: Value, idx: Value, oa: Value) {
        match self.const_of(code) {
            Some(0) => self.drop_rc_temp(lay, oa, idx),
            Some(_) => {}
            None => {
                let owned = self.b.ins().icmp_imm_s(IntCC::Equal, code, 0);
                self.when(owned, |g| g.drop_rc_temp(lay, oa, idx));
            }
        }
    }

    /// A field read: `o.name` on the operand (`code`, `idx`), or `name` alone (`this_field`,
    /// a field of `this`). In place when the operand is an instance of the class its cache
    /// holds (read from the same class), else through the helper, which fills the cache.
    fn field_read(&mut self, e: &Expr, code: Value, idx: Value, dst: u32, this_field: bool) -> CV {
        let cache = self.cache_value();
        let ev = self.node_value(NodeKind::Expr, addr(e));
        let slow = |g: &mut Self| -> CV {
            let dv = g.iconst(i64::from(dst));
            let tag = if this_field {
                g.call_vals(H::ThisField, &[ev, dv, cache])
            } else {
                g.call_vals(H::Member, &[ev, code, idx, dv, cache])
            };
            g.tagged_result(tag.expect("tag"), dst)
        };
        let lay = match self.lay {
            Some(l) if dst != NO_TEMP => l,
            _ => {
                self.cov.helper += 1;
                return slow(self);
            }
        };
        self.cov.native += 1;
        let tag_v = self.b.declare_var(types::I32);
        let bits_v = self.b.declare_var(types::I64);
        let oa = self.operand_addr(code, idx);
        let t = self.tag_at(oa);
        let is_inst = self
            .b
            .ins()
            .icmp_imm_s(IntCC::Equal, t, i64::from(LsValue::TAG_INSTANCE));
        let check = self.b.create_block();
        let fast = self.b.create_block();
        let slow_blk = self.b.create_block();
        let merge = self.b.create_block();
        self.b.ins().brif(is_inst, check, &[], slow_blk, &[]);
        let dirty = self.line_dirty;
        self.enter(check);
        let flags = MemFlagsData::trusted();
        let p = self.b.ins().load(types::I64, flags, oa, native::PAYLOAD);
        let cls = self
            .b
            .ins()
            .load(types::I64, flags, p, lay.rc_value + lay.inst_class);
        let cc = self
            .b
            .ins()
            .load(types::I64, flags, cache, native::CACHE_CLASS);
        let from = self.ctx_word(native::CTX_CLASS);
        let cf = self
            .b
            .ins()
            .load(types::I64, flags, cache, native::CACHE_FROM);
        let same_class = self.b.ins().icmp(IntCC::Equal, cls, cc);
        let same_from = self.b.ins().icmp(IntCC::Equal, from, cf);
        let ok = self.b.ins().band(same_class, same_from);
        self.b.ins().brif(ok, fast, &[], slow_blk, &[]);
        self.enter(fast);
        let k = self
            .b
            .ins()
            .load(types::I64, flags, cache, native::CACHE_INDEX);
        let buf = self.b.ins().load(
            types::I64,
            flags,
            p,
            lay.rc_value + lay.inst_fields + lay.vec_ptr,
        );
        let off = self.b.ins().imul_imm_s(k, native::VALUE_SIZE);
        let src = self.b.ins().iadd(buf, off);
        let (tag, bits) = self.copy_into(lay, src, dst);
        self.drop_operand(lay, code, idx, oa);
        self.b.def_var(tag_v, tag);
        self.b.def_var(bits_v, bits);
        self.jump(merge);
        self.b.switch_to_block(slow_blk);
        self.b.seal_block(slow_blk);
        self.line_dirty = dirty;
        if let CV::D { tag, bits, .. } = slow(self) {
            self.b.def_var(tag_v, tag);
            self.b.def_var(bits_v, bits);
        }
        self.jump(merge);
        self.b.seal_block(merge);
        self.join(merge);
        CV::D {
            tag: self.b.use_var(tag_v),
            bits: self.b.use_var(bits_v),
            temp: dst,
            full: true,
        }
    }

    /// `C.name`, a static field: read in place when its cache holds the reading class (the
    /// field exists and is visible from it), else through the helper, which fills it.
    fn static_read(&mut self, e: &Expr, dst: u32) -> CV {
        let cache = self.cache_value();
        let ev = self.node_value(NodeKind::Expr, addr(e));
        let slow = |g: &mut Self| -> CV {
            let dv = g.iconst(i64::from(dst));
            let status = g.call_vals(H::Static, &[ev, dv, cache]).expect("status");
            g.tagged_result(status, dst)
        };
        let lay = match self.lay {
            Some(l) if dst != NO_TEMP => l,
            _ => {
                self.cov.helper += 1;
                return slow(self);
            }
        };
        self.cov.native += 1;
        let tag_v = self.b.declare_var(types::I32);
        let bits_v = self.b.declare_var(types::I64);
        let flags = MemFlagsData::trusted();
        let cc = self
            .b
            .ins()
            .load(types::I64, flags, cache, native::CACHE_CLASS);
        let from = self.ctx_word(native::CTX_CLASS);
        let cf = self
            .b
            .ins()
            .load(types::I64, flags, cache, native::CACHE_FROM);
        let filled = self.b.ins().icmp_imm_s(IntCC::NotEqual, cc, 0);
        let same_from = self.b.ins().icmp(IntCC::Equal, from, cf);
        let ok = self.b.ins().band(filled, same_from);
        let fast = self.b.create_block();
        let slow_blk = self.b.create_block();
        let merge = self.b.create_block();
        self.b.ins().brif(ok, fast, &[], slow_blk, &[]);
        let dirty = self.line_dirty;
        self.enter(fast);
        let classes = self.ctx_word(native::CTX_CLASSES);
        let off = self.b.ins().imul_imm_s(cc, 8);
        let at = self.b.ins().iadd(classes, off);
        // The cache holds the declaring class plus one.
        let rc = self.b.ins().load(types::I64, flags, at, -8);
        let buf = self.b.ins().load(
            types::I64,
            flags,
            rc,
            lay.rc_value + lay.class_statics + lay.vec_ptr,
        );
        let j = self
            .b
            .ins()
            .load(types::I64, flags, cache, native::CACHE_INDEX);
        let off = self.b.ins().imul_imm_s(j, native::VALUE_SIZE);
        let src = self.b.ins().iadd(buf, off);
        let (tag, bits) = self.copy_into(lay, src, dst);
        self.b.def_var(tag_v, tag);
        self.b.def_var(bits_v, bits);
        self.jump(merge);
        self.enter(slow_blk);
        self.line_dirty = dirty;
        if let CV::D { tag, bits, .. } = slow(self) {
            self.b.def_var(tag_v, tag);
            self.b.def_var(bits_v, bits);
        }
        self.jump(merge);
        self.b.seal_block(merge);
        self.join(merge);
        CV::D {
            tag: self.b.use_var(tag_v),
            bits: self.b.use_var(bits_v),
            temp: dst,
            full: true,
        }
    }

    /// `o[k]` on the operand (`code`, `idx`): in place when it is an array and the key an
    /// integer in range (the element having the kind the read checks, if any), else through
    /// the helper.
    fn index_read(
        &mut self,
        e: &Expr,
        code: Value,
        idx: Value,
        key: IndexKey,
        check: &Conv,
        dst: u32,
    ) -> CV {
        // The element tags the read's check lets through unchanged (any when `None`).
        let accept: Option<u8> = match check {
            Conv::Int(_) => Some(LsValue::TAG_INT),
            Conv::Real(_) => Some(LsValue::TAG_REAL),
            Conv::Bool(_) => Some(LsValue::TAG_BOOL),
            Conv::Str(_) => Some(LsValue::TAG_STR),
            Conv::Big(_) => Some(LsValue::TAG_BIG),
            Conv::Array(..) => Some(LsValue::TAG_ARRAY),
            Conv::Map(..) => Some(LsValue::TAG_MAP),
            Conv::Set(..) => Some(LsValue::TAG_SET),
            _ => None,
        };
        let static_non_int = matches!(key, IndexKey::Value(CV::F(_) | CV::B(_), _));
        let slow = |g: &mut Self| -> CV {
            let (tk, has_int, kv) = match key {
                IndexKey::Int(v) => (g.iconst(i64::from(NO_TEMP)), g.iconst(1), v),
                IndexKey::Value(ck, t) => {
                    g.materialize(ck, t);
                    (g.iconst(i64::from(t)), g.iconst(0), g.iconst(0))
                }
            };
            let ev = g.node_value(NodeKind::Expr, addr(e));
            let dv = g.iconst(i64::from(dst));
            let tag = g
                .call_vals(H::IndexOf, &[ev, code, idx, tk, has_int, kv, dv])
                .expect("tag");
            g.tagged_result(tag, dst)
        };
        let lay = match self.lay {
            Some(l) if dst != NO_TEMP && !static_non_int => l,
            _ => {
                self.cov.helper += 1;
                return slow(self);
            }
        };
        self.cov.native += 1;
        let (kv, key_ok) = match key {
            IndexKey::Int(v) => (v, None),
            IndexKey::Value(ck, _) => {
                let ok = self.is_int(ck);
                (self.int_bits(ck), Some(ok))
            }
        };
        let tag_v = self.b.declare_var(types::I32);
        let bits_v = self.b.declare_var(types::I64);
        let oa = self.operand_addr(code, idx);
        let t = self.tag_at(oa);
        let is_array = self
            .b
            .ins()
            .icmp_imm_s(IntCC::Equal, t, i64::from(LsValue::TAG_ARRAY));
        let ok0 = match key_ok {
            Some(k) => self.b.ins().band(is_array, k),
            None => is_array,
        };
        let check_blk = self.b.create_block();
        let fast = self.b.create_block();
        let slow_blk = self.b.create_block();
        let merge = self.b.create_block();
        self.b.ins().brif(ok0, check_blk, &[], slow_blk, &[]);
        let dirty = self.line_dirty;
        self.enter(check_blk);
        let flags = MemFlagsData::trusted();
        let p = self.b.ins().load(types::I64, flags, oa, native::PAYLOAD);
        let vec = lay.rc_value + lay.array_items;
        let len = self.b.ins().load(types::I64, flags, p, vec + lay.vec_len);
        let buf = self.b.ins().load(types::I64, flags, p, vec + lay.vec_ptr);
        let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, kv, 0);
        let wrapped = self.b.ins().iadd(kv, len);
        let n = self.b.ins().select(neg, wrapped, kv);
        let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, n, len);
        let off = self.b.ins().imul_imm_s(n, native::VALUE_SIZE);
        let src = self.b.ins().iadd(buf, off);
        match accept {
            None => {
                self.b.ins().brif(inside, fast, &[], slow_blk, &[]);
            }
            Some(want) => {
                let elem = self.b.create_block();
                self.b.ins().brif(inside, elem, &[], slow_blk, &[]);
                self.enter(elem);
                let et = self.tag_at(src);
                let is_want = self.b.ins().icmp_imm_s(IntCC::Equal, et, i64::from(want));
                let is_null =
                    self.b
                        .ins()
                        .icmp_imm_s(IntCC::Equal, et, i64::from(LsValue::TAG_NULL));
                let ok = self.b.ins().bor(is_want, is_null);
                self.b.ins().brif(ok, fast, &[], slow_blk, &[]);
            }
        }
        self.enter(fast);
        // `U(1)`, charged by the read itself.
        let c = self.b.ins().load(types::I64, flags, self.ctr, 0);
        let c1 = self.b.ins().iadd_imm_s(c, 1);
        self.b.ins().store(flags, c1, self.ctr, 0);
        let (tag, bits) = self.copy_into(lay, src, dst);
        if let IndexKey::Value(CV::D { .. }, t) = key {
            // The key was an integer: its temporary (if it held it) is free again.
            let ta = self.temp_addr_of(t);
            let z = self.b.ins().iconst(types::I8, 0);
            self.b.ins().store(flags, z, ta, 0);
        }
        self.drop_operand(lay, code, idx, oa);
        self.b.def_var(tag_v, tag);
        self.b.def_var(bits_v, bits);
        self.jump(merge);
        self.b.switch_to_block(slow_blk);
        self.b.seal_block(slow_blk);
        self.line_dirty = dirty;
        if let CV::D { tag, bits, .. } = slow(self) {
            self.b.def_var(tag_v, tag);
            self.b.def_var(bits_v, bits);
        }
        self.jump(merge);
        self.b.seal_block(merge);
        self.join(merge);
        CV::D {
            tag: self.b.use_var(tag_v),
            bits: self.b.use_var(bits_v),
            temp: dst,
            full: true,
        }
    }

    /// Drops a held temporary (only a non-scalar when its tag is known).
    fn drop_held_one(&mut self, held: Held) {
        match held.1 {
            None => self.n_drop(held.0),
            Some(tag) => {
                let r = self.is_tag(tag, TAG_REF);
                self.when(r, |g| g.n_drop(held.0));
            }
        }
    }

    fn held_of(cv: CV, t: u32) -> Option<Held> {
        match cv {
            CV::D { tag, .. } => Some((t, Some(tag))),
            _ => None,
        }
    }

    // -----------------------------------------------------------------------------------------
    // Body

    fn function(&mut self, fi: FuncIdx) {
        let prog = self.prog;
        let func = &prog.funcs[fi];
        let n = self.facts.slots.len();
        self.reps = vec![Rep::Frame; n];
        for s in 0..n {
            let k = self.facts.slots[s];
            if k.scalar() {
                let v = self.b.declare_var(cl_type(k));
                let z = self.zero(k);
                self.b.def_var(v, z);
                self.reps[s] = Rep::Native(v, k);
            } else if self.facts.dynamic[s] {
                let tag = self.b.declare_var(types::I32);
                let bits = self.b.declare_var(types::I64);
                let t = self.alloc(1);
                let z = self.tag_const(TAG_NULL);
                self.b.def_var(tag, z);
                let z = self.iconst(0);
                self.b.def_var(bits, z);
                self.reps[s] = Rep::Dyn(tag, bits, t);
            }
        }
        if self.lay.is_some() {
            self.params_in_place(fi);
        } else {
            self.params_by_helpers(fi);
        }
        self.stmts(&func.body);
        self.jump(self.end_block);
        for (blk, code) in [
            (self.err_block, 4),
            (self.ret_block, 3),
            (self.end_block, 0),
        ] {
            self.b.switch_to_block(blk);
            let c = self.b.ins().iconst(types::I32, code);
            self.b.ins().return_(&[c]);
        }
    }

    /// Reads the parameters kept in registers or dynamic slots through the helpers (no
    /// runtime layout).
    fn params_by_helpers(&mut self, fi: FuncIdx) {
        let prog = self.prog;
        for p in &prog.funcs[fi].params {
            let slot = p.slot as i64;
            match self.rep(p.slot) {
                Rep::Native(v, k) => {
                    let x = match k {
                        Kind::Int => self.call(H::IntSlot, &[slot]),
                        Kind::Real => self.call(H::RealSlot, &[slot]),
                        _ => self
                            .call(H::BoolSlot, &[slot])
                            .map(|w| self.b.ins().ireduce(types::I8, w)),
                    };
                    if let Some(x) = x {
                        self.b.def_var(v, x);
                    }
                }
                Rep::Dyn(tag, bits, t) => {
                    self.call(H::LoadSlot, &[slot, i64::from(t)]);
                    let (tg, bt) = self.peek_temp(t);
                    self.b.def_var(tag, tg);
                    self.b.def_var(bits, bt);
                }
                Rep::Frame => {}
            }
        }
    }

    /// Reads the parameters kept in registers or dynamic slots from the temporaries the
    /// backend moved them into before the body runs ([`Layout::params`]): a dynamic slot's
    /// own temporary, a scratch one for a native slot (read as the interpreter's typed slot
    /// reads do: 0, 0.0 or `false` for a value of another kind).
    fn params_in_place(&mut self, fi: FuncIdx) {
        let prog = self.prog;
        let mark = self.top;
        let flags = MemFlagsData::trusted();
        for p in &prog.funcs[fi].params {
            match self.rep(p.slot) {
                Rep::Native(v, k) => {
                    let t = self.alloc(1);
                    self.params.push((p.slot, t));
                    let ta = self.temp_addr_of(t);
                    let d = self.tag_at(ta);
                    let x = match k {
                        Kind::Int => {
                            let w = self.b.ins().load(types::I64, flags, ta, native::PAYLOAD);
                            let ok = self.b.ins().icmp_imm_s(
                                IntCC::Equal,
                                d,
                                i64::from(LsValue::TAG_INT),
                            );
                            let z = self.iconst(0);
                            self.b.ins().select(ok, w, z)
                        }
                        Kind::Real => {
                            let w = self.b.ins().load(types::F64, flags, ta, native::PAYLOAD);
                            let ok = self.b.ins().icmp_imm_s(
                                IntCC::Equal,
                                d,
                                i64::from(LsValue::TAG_REAL),
                            );
                            let z = self.b.ins().f64const(0.0);
                            self.b.ins().select(ok, w, z)
                        }
                        _ => {
                            let w = self.b.ins().uload8(types::I64, flags, ta, native::PAYLOAD);
                            let ok = self.b.ins().icmp_imm_s(
                                IntCC::Equal,
                                d,
                                i64::from(LsValue::TAG_BOOL),
                            );
                            let set = self.b.ins().icmp_imm_s(IntCC::NotEqual, w, 0);
                            self.b.ins().band(ok, set)
                        }
                    };
                    self.b.def_var(v, x);
                }
                Rep::Dyn(tag, bits, t) => {
                    self.params.push((p.slot, t));
                    let ta = self.temp_addr_of(t);
                    let d = self.tag_at(ta);
                    let w = self.b.ins().load(types::I64, flags, ta, native::PAYLOAD);
                    let (tg, bt) = self.tag_bits(d, w);
                    self.b.def_var(tag, tg);
                    self.b.def_var(bits, bt);
                }
                Rep::Frame => {}
            }
        }
        self.top = mark;
    }

    fn zero(&mut self, k: Kind) -> Value {
        match k {
            Kind::Real => self.b.ins().f64const(0.0),
            Kind::Bool => self.b.ins().iconst(types::I8, 0),
            _ => self.iconst(0),
        }
    }

    fn stmts(&mut self, ss: &[Stmt]) {
        for s in ss {
            self.stmt(s);
        }
    }

    /// Drops the held temporaries above `depth` (leaving a construct by a jump).
    fn drop_held(&mut self, depth: usize) {
        let held: Vec<Held> = self.held[depth..].to_vec();
        for h in held.into_iter().rev() {
            self.drop_held_one(h);
        }
    }

    fn break_to(&mut self, cont: bool) {
        match self.loops.last() {
            Some(l) => {
                let (target, depth) = (if cont { l.cont } else { l.brk }, l.held);
                self.drop_held(depth);
                self.jump(target);
            }
            None => {
                let end = self.end_block;
                self.jump(end);
            }
        }
        self.dead();
    }

    fn stmt(&mut self, s: &Stmt) {
        if analysis::stmt_fallback(s) {
            self.exec_fallback(s);
            return;
        }
        let mark = self.top;
        match s {
            Stmt::Line(file, line) => {
                let packed = (i64::from(*file) << 32) | i64::from(*line);
                let v = self.iconst(packed);
                self.b.def_var(self.line, v);
                self.line_dirty = true;
            }
            Stmt::Expr(e, cost) => {
                self.effect(e);
                if *cost > 0 {
                    self.charge(*cost);
                }
            }
            Stmt::Result(e, cost) => {
                let t = self.alloc(1);
                self.value(e, t);
                if *cost > 0 {
                    self.charge(*cost);
                }
                self.n_ret(t);
                self.jump(self.ret_block);
                self.dead();
            }
            Stmt::Decl {
                slot,
                init,
                conv,
                cost,
                ..
            } => {
                self.cov.native += 1;
                match self.rep(*slot) {
                    Rep::Native(v, k) => {
                        let x = match init {
                            Some(e) => self.converted(e, conv, k),
                            None => self.zero(k),
                        };
                        self.b.def_var(v, x);
                    }
                    Rep::Dyn(..) => {
                        let t = self.alloc(1);
                        let cv = match init {
                            Some(e) => {
                                let cv = self.expr(e, t);
                                self.convert_dyn(cv, conv, t)
                            }
                            None if conv.is_none() => self.null_cv(t),
                            None => self.tagged(H::Default, &[addr(conv), i64::from(t)], t),
                        };
                        self.store_dyn(*slot, cv, t);
                    }
                    Rep::Frame => {
                        let t = self.alloc(1);
                        if let Some(e) = init {
                            self.value(e, t);
                        }
                        self.checked(H::Decl, &[addr(s), i64::from(t)]);
                    }
                }
                self.charge(*cost);
            }
            Stmt::Global {
                init, cost, index, ..
            } => {
                let go = self.call(H::GlobalBegin, &[*index as i64]).expect("answer");
                let run = self.b.create_block();
                let after = self.b.create_block();
                self.b.ins().brif(go, run, &[], after, &[]);
                self.enter(run);
                let t = self.alloc(1);
                if let Some(e) = init {
                    self.value(e, t);
                }
                self.checked(H::GlobalSet, &[addr(s), i64::from(t)]);
                if *cost > 0 {
                    self.charge(*cost);
                }
                self.charge(1);
                self.jump(after);
                self.b.seal_block(after);
                self.join(after);
            }
            Stmt::Return(e, cost) => {
                if *cost > 0 {
                    self.charge(*cost);
                }
                if let Some(e) = e {
                    let t = self.alloc(1);
                    self.value(e, t);
                    self.n_ret(t);
                }
                self.jump(self.ret_block);
                self.dead();
            }
            Stmt::ReturnOpt(e, cost) => {
                if *cost > 0 {
                    self.charge(*cost);
                }
                match e {
                    None => {
                        self.jump(self.ret_block);
                        self.dead();
                    }
                    Some(e) => {
                        let t = self.alloc(1);
                        self.value(e, t);
                        let c = self.call(H::Truthy, &[i64::from(t)]).expect("truthy");
                        let yes = self.b.create_block();
                        let no = self.b.create_block();
                        self.b.ins().brif(c, yes, &[], no, &[]);
                        self.enter(yes);
                        self.n_ret(t);
                        self.jump(self.ret_block);
                        self.enter(no);
                        self.n_drop(t);
                    }
                }
            }
            Stmt::If(c, a, bb) => {
                let (cv, held) = self.cond(c);
                let then = self.b.create_block();
                let els = self.b.create_block();
                let merge = self.b.create_block();
                self.b.ins().brif(cv, then, &[], els, &[]);
                if let Some(h) = held {
                    self.held.push(h);
                }
                let dirty = self.line_dirty;
                self.enter(then);
                self.stmts(a);
                self.jump(merge);
                self.enter(els);
                self.line_dirty = dirty;
                self.stmts(bb);
                self.jump(merge);
                self.b.seal_block(merge);
                self.join(merge);
                if let Some(h) = held {
                    self.held.pop();
                    self.drop_held_one(h);
                }
            }
            Stmt::While(c, body) => {
                let head = self.b.create_block();
                let body_blk = self.b.create_block();
                let cont = self.b.create_block();
                let exit = self.b.create_block();
                self.jump(head);
                self.join(head);
                let (cv, held) = self.cond(c);
                let no = self.b.create_block();
                self.b.ins().brif(cv, body_blk, &[], no, &[]);
                self.enter(no);
                if let Some(h) = held {
                    self.drop_held_one(h);
                }
                self.jump(exit);
                self.enter(body_blk);
                let depth = self.held.len();
                if let Some(h) = held {
                    self.held.push(h);
                }
                self.charge(1);
                self.loops.push(Loop {
                    brk: exit,
                    cont,
                    held: depth,
                });
                self.stmts(body);
                self.loops.pop();
                self.jump(cont);
                self.b.seal_block(cont);
                self.join(cont);
                if let Some(h) = held {
                    self.held.pop();
                    self.drop_held_one(h);
                }
                self.jump(head);
                self.b.seal_block(head);
                self.b.seal_block(exit);
                self.join(exit);
            }
            Stmt::DoWhile(body, c) => {
                let head = self.b.create_block();
                let cont = self.b.create_block();
                let exit = self.b.create_block();
                self.jump(head);
                self.join(head);
                self.charge(1);
                let depth = self.held.len();
                self.loops.push(Loop {
                    brk: exit,
                    cont,
                    held: depth,
                });
                self.stmts(body);
                self.loops.pop();
                self.jump(cont);
                self.b.seal_block(cont);
                self.join(cont);
                let (cv, held) = self.cond(c);
                if let Some(h) = held {
                    self.drop_held_one(h);
                }
                self.b.ins().brif(cv, head, &[], exit, &[]);
                self.b.seal_block(head);
                self.b.seal_block(exit);
                self.join(exit);
            }
            Stmt::For {
                init,
                cond,
                incr,
                body,
            } => {
                self.stmts(init);
                let head = self.b.create_block();
                let body_blk = self.b.create_block();
                let cont = self.b.create_block();
                let exit = self.b.create_block();
                self.jump(head);
                self.join(head);
                let (cv, held) = self.cond(cond);
                let no = self.b.create_block();
                self.b.ins().brif(cv, body_blk, &[], no, &[]);
                self.enter(no);
                if let Some(h) = held {
                    self.drop_held_one(h);
                }
                self.jump(exit);
                self.enter(body_blk);
                let depth = self.held.len();
                if let Some(h) = held {
                    self.held.push(h);
                }
                self.charge(1);
                self.loops.push(Loop {
                    brk: exit,
                    cont,
                    held: depth,
                });
                self.stmts(body);
                self.loops.pop();
                self.jump(cont);
                self.b.seal_block(cont);
                self.join(cont);
                self.effect(incr);
                if let Some(h) = held {
                    self.held.pop();
                    self.drop_held_one(h);
                }
                self.jump(head);
                self.b.seal_block(head);
                self.b.seal_block(exit);
                self.join(exit);
            }
            Stmt::ForIn {
                key,
                value,
                iterable,
                elem_cost,
                body,
                ..
            } => self.for_in(s, key.as_ref(), value, iterable, *elem_cost, body),
            Stmt::Break => {
                self.charge(1);
                self.break_to(false);
            }
            Stmt::Continue => {
                self.charge(1);
                self.break_to(true);
            }
            Stmt::Block(b) => self.stmts(b),
            Stmt::Switch { .. } => self.exec_fallback(s),
        }
        self.top = mark;
    }

    fn exec_fallback(&mut self, s: &Stmt) {
        self.cov.interpreted += count_stmt(s);
        let r = self.call(H::Exec, &[addr(s)]).expect("step");
        // The interpreter recorded positions of its own: take the current one back.
        let l = self.get_line();
        self.b.def_var(self.line, l);
        self.line_dirty = false;
        let next = self.b.create_block();
        let other = self.b.create_block();
        self.b.ins().brif(r, other, &[], next, &[]);
        self.enter(other);
        let err = self.b.ins().icmp_imm_s(IntCC::Equal, r, 4);
        self.check(err);
        let ret = self.b.ins().icmp_imm_s(IntCC::Equal, r, 3);
        let not_ret = self.b.create_block();
        self.b.ins().brif(ret, self.ret_block, &[], not_ret, &[]);
        self.enter(not_ret);
        let is_break = self.b.ins().icmp_imm_s(IntCC::Equal, r, 1);
        let brk = self.b.create_block();
        let cont = self.b.create_block();
        self.b.ins().brif(is_break, brk, &[], cont, &[]);
        self.enter(brk);
        self.break_to(false);
        self.jump(next);
        self.enter(cont);
        self.break_to(true);
        self.jump(next);
        self.b.seal_block(next);
        self.b.switch_to_block(next);
    }

    fn for_in(
        &mut self,
        s: &Stmt,
        key: Option<&Place>,
        value: &Place,
        iterable: &Expr,
        elem_cost: i64,
        body: &[Stmt],
    ) {
        let t = self.alloc(1);
        self.value(iterable, t);
        // An array is walked in place (live: its length is read at each step, as the
        // interpreter's walk does); the walk the helper started keeps it alive.
        let array = self.lay.map(|lay| {
            let ta = self.temp_addr_of(t);
            let d = self.tag_at(ta);
            let is = self
                .b
                .ins()
                .icmp_imm_s(IntCC::Equal, d, i64::from(LsValue::TAG_ARRAY));
            let p = self
                .b
                .ins()
                .load(types::I64, MemFlagsData::trusted(), ta, native::PAYLOAD);
            (lay, is, p)
        });
        let it = self.iters;
        self.iters += 1;
        let go = self.answer(H::IterStart, &[addr(s), i64::from(t), i64::from(it)]);
        let head = self.b.create_block();
        let after = self.b.create_block();
        let index = self.b.declare_var(types::I64);
        let zero = self.iconst(0);
        self.b.def_var(index, zero);
        self.b.ins().brif(go, head, &[], after, &[]);
        let tk = if key.is_some() {
            self.alloc(1)
        } else {
            NO_TEMP
        };
        let tv = self.alloc(1);
        let vtag_v = self.b.declare_var(types::I32);
        let vbits_v = self.b.declare_var(types::I64);
        let ktag_v = self.b.declare_var(types::I32);
        let kbits_v = self.b.declare_var(types::I64);
        self.join(head);
        let body_blk = self.b.create_block();
        let exit = self.b.create_block();
        let helper = self.b.create_block();
        let dirty = self.line_dirty;
        if let Some((lay, is, p)) = array {
            self.cov.native += 1;
            let nat = self.b.create_block();
            self.b.ins().brif(is, nat, &[], helper, &[]);
            self.enter(nat);
            let flags = MemFlagsData::trusted();
            let vec = lay.rc_value + lay.array_items;
            let len = self.b.ins().load(types::I64, flags, p, vec + lay.vec_len);
            let i = self.b.use_var(index);
            let has = self.b.ins().icmp(IntCC::SignedLessThan, i, len);
            let next = self.b.create_block();
            self.b.ins().brif(has, next, &[], exit, &[]);
            self.enter(next);
            let buf = self.b.ins().load(types::I64, flags, p, vec + lay.vec_ptr);
            let off = self.b.ins().imul_imm_s(i, native::VALUE_SIZE);
            let src = self.b.ins().iadd(buf, off);
            let (vt, vb) = self.copy_into(lay, src, tv);
            let kt = self.tag_const(TAG_INT);
            if tk != NO_TEMP {
                self.n_box(tk, kt, i);
            }
            let i1 = self.b.ins().iadd_imm_s(i, 1);
            self.b.def_var(index, i1);
            self.b.def_var(vtag_v, vt);
            self.b.def_var(vbits_v, vb);
            self.b.def_var(ktag_v, kt);
            self.b.def_var(kbits_v, i);
            self.jump(body_blk);
        } else {
            self.jump(helper);
        }
        self.enter(helper);
        self.line_dirty = dirty;
        let has = self.answer(H::IterNext, &[i64::from(it), i64::from(tk), i64::from(tv)]);
        let got = self.b.create_block();
        self.b.ins().brif(has, got, &[], exit, &[]);
        self.enter(got);
        let vt = self.call_out_tag(0);
        let vb = self.out_load(1);
        let kt = self.call_out_tag(2);
        let kb = self.out_load(3);
        self.b.def_var(vtag_v, vt);
        self.b.def_var(vbits_v, vb);
        self.b.def_var(ktag_v, kt);
        self.b.def_var(kbits_v, kb);
        self.jump(body_blk);
        self.b.seal_block(body_blk);
        self.join(body_blk);
        self.charge(elem_cost);
        let vtag = self.b.use_var(vtag_v);
        let vbits = self.b.use_var(vbits_v);
        let ktag = self.b.use_var(ktag_v);
        let kbits = self.b.use_var(kbits_v);
        if let Some(k) = key {
            let cv = CV::D {
                tag: ktag,
                bits: kbits,
                temp: tk,
                full: true,
            };
            self.store_place(k, cv, tk);
        }
        let cv = CV::D {
            tag: vtag,
            bits: vbits,
            temp: tv,
            full: true,
        };
        self.store_place(value, cv, tv);
        let depth = self.held.len();
        self.loops.push(Loop {
            brk: exit,
            cont: head,
            held: depth,
        });
        self.stmts(body);
        self.loops.pop();
        self.jump(head);
        self.b.seal_block(head);
        self.b.seal_block(exit);
        self.join(exit);
        self.call(H::IterEnd, &[i64::from(it)]);
        self.jump(after);
        self.b.seal_block(after);
        self.join(after);
    }

    /// The tag written at index `i` of the out area.
    fn call_out_tag(&mut self, i: i32) -> Value {
        let v = self.out_load(i);
        self.b.ins().ireduce(types::I32, v)
    }

    /// Stores a loop variable's value (in temporary `t`) into place `p`.
    fn store_place(&mut self, p: &Place, cv: CV, t: u32) {
        if let Place::Local(s, conv) = p {
            match self.rep(*s) {
                Rep::Native(v, k) => {
                    let d = self.tagged(H::Convert, &[addr(conv), i64::from(t), i64::from(t)], t);
                    let x = self.unbox(d, k);
                    self.b.def_var(v, x);
                    return;
                }
                Rep::Dyn(..) => {
                    let cv = self.convert_dyn(cv, conv, t);
                    self.store_dyn(*s, cv, t);
                    return;
                }
                Rep::Frame => {}
            }
        }
        self.tagged(
            H::Write,
            &[addr(p), i64::from(t), i64::from(NO_TEMP)],
            NO_TEMP,
        );
    }

    // -----------------------------------------------------------------------------------------
    // Dynamic slots

    /// Applies the typed-slot conversion `conv` to a value (its non-scalar value in `t`).
    fn convert_dyn(&mut self, cv: CV, conv: &Conv, t: u32) -> CV {
        if conv.is_none() {
            return cv;
        }
        self.materialize(cv, t);
        self.tagged(H::Convert, &[addr(conv), i64::from(t), i64::from(t)], t)
    }

    fn read_dyn(&mut self, s: usize, dst: u32) -> CV {
        let Rep::Dyn(tv, bv, st) = self.rep(s) else {
            unreachable!("dynamic slot");
        };
        self.cov.native += 1;
        let tag = self.b.use_var(tv);
        let bits = self.b.use_var(bv);
        if dst != NO_TEMP {
            let r = self.is_tag(tag, TAG_REF);
            self.when(r, |g| {
                g.n_clone(st, dst);
            });
        }
        CV::D {
            tag,
            bits,
            temp: dst,
            full: false,
        }
    }

    /// Stores `cv` (its non-scalar value in temporary `t`) into dynamic slot `s`.
    fn store_dyn(&mut self, s: usize, cv: CV, t: u32) {
        let Rep::Dyn(tv, bv, st) = self.rep(s) else {
            unreachable!("dynamic slot");
        };
        let (tag, bits) = self.dyn_parts(cv, t);
        let old = self.b.use_var(tv);
        let new_ref = self.is_tag(tag, TAG_REF);
        let old_ref = self.is_tag(old, TAG_REF);
        let any = self.b.ins().bor(new_ref, old_ref);
        self.when(any, |g| {
            if g.lay.is_none() {
                let a = g.iconst(i64::from(st));
                let b = g.iconst(i64::from(t));
                let w = g.b.ins().uextend(types::I32, new_ref);
                g.call_vals(H::StoreSlot, &[a, b, w]);
                return;
            }
            let yes = g.b.create_block();
            let no = g.b.create_block();
            let merge = g.b.create_block();
            g.b.ins().brif(new_ref, yes, &[], no, &[]);
            g.enter(yes);
            g.n_mov(t, st);
            g.jump(merge);
            g.enter(no);
            g.n_drop(st);
            g.jump(merge);
            g.enter(merge);
        });
        self.b.def_var(tv, tag);
        self.b.def_var(bv, bits);
    }

    // -----------------------------------------------------------------------------------------
    // Expressions

    /// Evaluates `e` for its effects only.
    fn effect(&mut self, e: &Expr) {
        let mark = self.top;
        self.expr(e, NO_TEMP);
        self.top = mark;
    }

    /// Evaluates `e` into temporary `dst`.
    fn value(&mut self, e: &Expr, dst: u32) {
        let mark = self.top;
        let cv = self.expr(e, dst);
        self.materialize(cv, dst);
        self.top = mark;
    }

    /// Evaluates `e`: a static scalar for scalar kinds, else a dynamic value whose
    /// non-scalar value is in `dst`.
    fn expr(&mut self, e: &Expr, dst: u32) -> CV {
        let k = self.kind(e);
        let mark = self.top;
        let r = match k {
            Kind::Int => CV::I(self.scalar_inner(e, k)),
            Kind::Real => CV::F(self.scalar_inner(e, k)),
            Kind::Bool => CV::B(self.scalar_inner(e, k)),
            _ => self.dynamic(e, dst),
        };
        self.top = mark;
        r
    }

    /// Evaluates `e`, whose kind is a scalar, natively.
    fn scalar(&mut self, e: &Expr) -> Value {
        let k = self.kind(e);
        let mark = self.top;
        let v = self.scalar_inner(e, k);
        self.top = mark;
        v
    }

    /// Truthiness of `e` as an `i8`, with the temporary holding its value when it may not be
    /// a scalar (kept alive until the caller drops it, as the interpreter does).
    fn cond(&mut self, e: &Expr) -> (Value, Option<Held>) {
        match self.kind(e) {
            k if k.scalar() => {
                let v = self.scalar(e);
                let cv = match k {
                    Kind::Int => CV::I(v),
                    Kind::Real => CV::F(v),
                    _ => CV::B(v),
                };
                (self.truth(cv), None)
            }
            _ => {
                let t = self.alloc(1);
                let cv = self.expr(e, t);
                let c = self.truth(cv);
                (c, Self::held_of(cv, t))
            }
        }
    }

    /// Converts scalar `v` of kind `from` to kind `to` (as the typed-slot conversion does).
    fn conv_scalar(&mut self, v: Value, from: Kind, to: Kind) -> Value {
        if from == to {
            return v;
        }
        match (from, to) {
            (Kind::Real, Kind::Int) => self.b.ins().fcvt_to_sint_sat(types::I64, v),
            (Kind::Bool, Kind::Int) => self.b.ins().uextend(types::I64, v),
            (Kind::Int, Kind::Real) => self.b.ins().fcvt_from_sint(types::F64, v),
            (Kind::Bool, Kind::Real) => {
                let i = self.b.ins().uextend(types::I64, v);
                self.b.ins().fcvt_from_sint(types::F64, i)
            }
            (Kind::Int, Kind::Bool) => self.b.ins().icmp_imm_s(IntCC::NotEqual, v, 0),
            (Kind::Real, _) => {
                let z = self.b.ins().f64const(0.0);
                self.b.ins().fcmp(FloatCC::NotEqual, v, z)
            }
            _ => v,
        }
    }

    /// Evaluates `e` and converts it with `conv` into a scalar of kind `to`.
    fn converted(&mut self, e: &Expr, conv: &Conv, to: Kind) -> Value {
        let k = self.kind(e);
        if k.scalar() {
            let v = self.scalar(e);
            return self.conv_scalar(v, k, to);
        }
        let t = self.alloc(1);
        self.value(e, t);
        let d = self.tagged(H::Convert, &[addr(conv), i64::from(t), i64::from(t)], t);
        self.unbox(d, to)
    }

    /// Integer `a op b` (`IntDiv`/`Mod` fail on zero; wrap on -1).
    fn int_op(&mut self, op: BinOp, a: Value, b: Value) -> Value {
        let ins = self.b.ins();
        match op {
            BinOp::Add => ins.iadd(a, b),
            BinOp::Sub => ins.isub(a, b),
            BinOp::Mul => ins.imul(a, b),
            BinOp::BitAnd => ins.band(a, b),
            BinOp::BitOr => ins.bor(a, b),
            BinOp::BitXor => ins.bxor(a, b),
            BinOp::Shl => ins.ishl(a, b),
            BinOp::Shr => ins.sshr(a, b),
            BinOp::UShr => ins.ushr(a, b),
            // Oracle (upstream c0918bf): v1–4 keep the double power truncated, the
            // interpreter's rounding (`7 ** 22` = 3909821048582988288).
            BinOp::Pow if self.pre5 => self.raw_call(H::LegacyIntPow, &[a, b]).expect("result"),
            BinOp::Pow => self.raw_call(H::LongPow, &[a, b]).expect("result"),
            _ => {
                let zero = self.b.ins().icmp_imm_s(IntCC::Equal, b, 0);
                self.fail_if(zero, 1);
                let minus1 = self.b.ins().icmp_imm_s(IntCC::Equal, b, -1);
                let one = self.iconst(1);
                let safe_b = self.b.ins().select(minus1, one, b);
                if op == BinOp::Mod {
                    let r = self.b.ins().srem(a, safe_b);
                    let z = self.iconst(0);
                    self.b.ins().select(minus1, z, r)
                } else {
                    let r = self.b.ins().sdiv(a, safe_b);
                    let neg = self.b.ins().ineg(a);
                    self.b.ins().select(minus1, neg, r)
                }
            }
        }
    }

    /// Real `a op b` (`+ - * / % **`).
    fn real_op(&mut self, op: BinOp, x: Value, y: Value) -> Value {
        match op {
            BinOp::Add => self.b.ins().fadd(x, y),
            BinOp::Sub => self.b.ins().fsub(x, y),
            BinOp::Mul => self.b.ins().fmul(x, y),
            BinOp::Pow | BinOp::Mod => {
                let hlp = if op == BinOp::Pow {
                    H::JavaPow
                } else {
                    H::Fmod
                };
                self.raw_call(hlp, &[x, y]).expect("result")
            }
            _ => self.b.ins().fdiv(x, y),
        }
    }

    /// `a op b` on static scalars of kinds `ka`, `kb` (`binary_kind` is scalar).
    fn arith(&mut self, op: BinOp, a: Value, ka: Kind, b: Value, kb: Kind) -> Value {
        self.cov.native += 1;
        if ka == Kind::Int && kb == Kind::Int {
            if op == BinOp::Div {
                let x = self.b.ins().fcvt_from_sint(types::F64, a);
                let y = self.b.ins().fcvt_from_sint(types::F64, b);
                return self.b.ins().fdiv(x, y);
            }
            return self.int_op(op, a, b);
        }
        let x = self.real_of(Self::static_cv(a, ka));
        let y = self.real_of(Self::static_cv(b, kb));
        self.real_op(op, x, y)
    }

    fn static_cv(v: Value, k: Kind) -> CV {
        match k {
            Kind::Int => CV::I(v),
            Kind::Real => CV::F(v),
            _ => CV::B(v),
        }
    }

    /// A comparison (`< <= > >=`) of two numbers.
    fn num_compare(&mut self, op: BinOp, a: CV, b: CV) -> Value {
        let (icc, fcc) = match op {
            BinOp::Lt => (IntCC::SignedLessThan, FloatCC::LessThan),
            BinOp::Le => (IntCC::SignedLessThanOrEqual, FloatCC::LessThanOrEqual),
            BinOp::Gt => (IntCC::SignedGreaterThan, FloatCC::GreaterThan),
            _ => (IntCC::SignedGreaterThanOrEqual, FloatCC::GreaterThanOrEqual),
        };
        if let (CV::I(x), CV::I(y)) = (a, b) {
            return self.b.ins().icmp(icc, x, y);
        }
        if matches!(a, CV::F(_)) || matches!(b, CV::F(_)) {
            let x = self.real_of(a);
            let y = self.real_of(b);
            return self.b.ins().fcmp(fcc, x, y);
        }
        let ia = self.is_int(a);
        let ib = self.is_int(b);
        let both = self.b.ins().band(ia, ib);
        let xi = self.int_bits(a);
        let yi = self.int_bits(b);
        let ri = self.b.ins().icmp(icc, xi, yi);
        let x = self.real_of(a);
        let y = self.real_of(b);
        let rf = self.b.ins().fcmp(fcc, x, y);
        self.b.ins().select(both, ri, rf)
    }

    /// `a == b` (strict) when at least one is null or both have the same scalar tag: the
    /// condition (`i8`) and the result (`i8`).
    fn strict_eq_fast(&mut self, a: CV, b: CV) -> (Value, Value) {
        let ta = self.tag_of(a);
        let tb = self.tag_of(b);
        let (ba, bb) = (self.bits_any(a), self.bits_any(b));
        let na = self.is_tag(ta, TAG_NULL);
        let nb = self.is_tag(tb, TAG_NULL);
        let anynull = self.b.ins().bor(na, nb);
        let bothnull = self.b.ins().band(na, nb);
        let same = self.b.ins().icmp(IntCC::Equal, ta, tb);
        let not_ref = self
            .b
            .ins()
            .icmp_imm_s(IntCC::NotEqual, ta, i64::from(TAG_REF));
        let same_scalar = self.b.ins().band(same, not_ref);
        let ok = self.b.ins().bor(anynull, same_scalar);
        let xf = self.f64_of_bits(ba);
        let yf = self.f64_of_bits(bb);
        let feq = self.b.ins().fcmp(FloatCC::Equal, xf, yf);
        let ieq = self.b.ins().icmp(IntCC::Equal, ba, bb);
        let is_real = self.is_tag(ta, TAG_REAL);
        let veq = self.b.ins().select(is_real, feq, ieq);
        let r = self.b.ins().select(anynull, bothnull, veq);
        (ok, r)
    }

    /// The 64 bits of a value (IEEE bits for reals).
    fn bits_any(&mut self, cv: CV) -> Value {
        match cv {
            CV::I(v) => v,
            CV::F(v) => self.bits_of_f64(v),
            CV::B(v) => self.b.ins().uextend(types::I64, v),
            CV::D { bits, .. } => bits,
        }
    }

    /// `a op b` for an operator yielding a boolean.
    fn bool_binary(&mut self, e: &Expr, op: BinOp, a: &Expr, b: &Expr) -> Value {
        let ta = self.alloc(2);
        let ca = self.expr(a, ta);
        let cb = self.expr(b, ta + 1);
        let statics = !matches!(ca, CV::D { .. }) && !matches!(cb, CV::D { .. });
        if op == BinOp::Xor {
            self.cov.native += 1;
            let x = self.truth(ca);
            let y = self.truth(cb);
            for (cv, t) in [(ca, ta), (cb, ta + 1)] {
                if let Some(h) = Self::held_of(cv, t) {
                    self.drop_held_one(h);
                }
            }
            return self.b.ins().bxor(x, y);
        }
        // The fast-path condition and the native result.
        let fast: Option<(Value, Value)> = match op {
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                if statics && (matches!(ca, CV::B(_)) || matches!(cb, CV::B(_))) {
                    None
                } else {
                    let na = self.is_num(ca);
                    let nb = self.is_num(cb);
                    let ok = self.b.ins().band(na, nb);
                    let r = self.num_compare(op, ca, cb);
                    Some((ok, r))
                }
            }
            BinOp::Eq | BinOp::Ne => {
                let (ok, r) = self.strict_eq_fast(ca, cb);
                let r = if op == BinOp::Ne {
                    self.b.ins().bxor_imm_s(r, 1)
                } else {
                    r
                };
                Some((ok, r))
            }
            BinOp::LooseEq | BinOp::LooseNe => {
                let ia = self.is_int(ca);
                let ib = self.is_int(cb);
                let ok = self.b.ins().band(ia, ib);
                let x = self.int_bits(ca);
                let y = self.int_bits(cb);
                let cc = if op == BinOp::LooseEq {
                    IntCC::Equal
                } else {
                    IntCC::NotEqual
                };
                let r = self.b.ins().icmp(cc, x, y);
                Some((ok, r))
            }
            _ => None,
        };
        let Some((ok, r)) = fast else {
            self.materialize(ca, ta);
            self.materialize(cb, ta + 1);
            return self.answer(H::BinaryBool, &[addr(e), i64::from(ta), i64::from(ta + 1)]);
        };
        self.cov.native += 1;
        let var = self.b.declare_var(types::I8);
        self.b.def_var(var, r);
        let fast_blk = self.b.create_block();
        let slow = self.b.create_block();
        let merge = self.b.create_block();
        self.b.ins().brif(ok, fast_blk, &[], slow, &[]);
        let dirty = self.line_dirty;
        self.enter(fast_blk);
        if matches!(op, BinOp::Eq | BinOp::Ne) {
            // Compared with null: a non-scalar operand is dropped as by the operator.
            for (cv, t) in [(ca, ta), (cb, ta + 1)] {
                if let Some(h) = Self::held_of(cv, t) {
                    self.drop_held_one(h);
                }
            }
        }
        self.jump(merge);
        self.enter(slow);
        self.line_dirty = dirty;
        self.materialize(ca, ta);
        self.materialize(cb, ta + 1);
        let x = self.answer(H::BinaryBool, &[addr(e), i64::from(ta), i64::from(ta + 1)]);
        self.b.def_var(var, x);
        self.jump(merge);
        self.enter(merge);
        self.line_dirty |= dirty;
        self.b.use_var(var)
    }

    /// Arithmetic `a op b` of dynamic kind into `dst`: native when both operands are
    /// numbers (integers for the integer-only operators), else the runtime operator.
    fn arith_dyn(&mut self, e: &Expr, op: BinOp, a: &Expr, b: &Expr, dst: u32) -> CV {
        let ta = self.alloc(2);
        let ca = self.expr(a, ta);
        let cb = self.expr(b, ta + 1);
        let int_only = matches!(
            op,
            BinOp::IntDiv
                | BinOp::BitAnd
                | BinOp::BitOr
                | BinOp::BitXor
                | BinOp::Shl
                | BinOp::Shr
                | BinOp::UShr
        );
        let numeric = matches!(
            op,
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow
        );
        if !int_only && !numeric {
            self.materialize(ca, ta);
            self.materialize(cb, ta + 1);
            return self.tagged(
                H::Binary,
                &[addr(e), i64::from(ta), i64::from(ta + 1), i64::from(dst)],
                dst,
            );
        }
        self.cov.native += 1;
        let tag_v = self.b.declare_var(types::I32);
        let bits_v = self.b.declare_var(types::I64);
        let ok = if int_only {
            let ia = self.is_int(ca);
            let ib = self.is_int(cb);
            self.b.ins().band(ia, ib)
        } else {
            let na = self.is_num(ca);
            let nb = self.is_num(cb);
            self.b.ins().band(na, nb)
        };
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let merge = self.b.create_block();
        self.b.ins().brif(ok, fast, &[], slow, &[]);
        let dirty = self.line_dirty;
        self.enter(fast);
        if int_only {
            let x = self.int_bits(ca);
            let y = self.int_bits(cb);
            let r = self.int_op(op, x, y);
            let t = self.tag_const(TAG_INT);
            self.b.def_var(tag_v, t);
            self.b.def_var(bits_v, r);
        } else if op == BinOp::Div {
            let x = self.real_of(ca);
            let y = self.real_of(cb);
            let r = self.b.ins().fdiv(x, y);
            let r = self.bits_of_f64(r);
            let t = self.tag_const(TAG_REAL);
            self.b.def_var(tag_v, t);
            self.b.def_var(bits_v, r);
        } else {
            let ia = self.is_int(ca);
            let ib = self.is_int(cb);
            let both = self.b.ins().band(ia, ib);
            let ints = self.b.create_block();
            let reals = self.b.create_block();
            self.b.ins().brif(both, ints, &[], reals, &[]);
            self.enter(ints);
            let x = self.int_bits(ca);
            let y = self.int_bits(cb);
            let r = self.int_op(op, x, y);
            let t = self.tag_const(TAG_INT);
            self.b.def_var(tag_v, t);
            self.b.def_var(bits_v, r);
            self.jump(merge);
            self.enter(reals);
            let x = self.real_of(ca);
            let y = self.real_of(cb);
            let r = self.real_op(op, x, y);
            let r = self.bits_of_f64(r);
            let t = self.tag_const(TAG_REAL);
            self.b.def_var(tag_v, t);
            self.b.def_var(bits_v, r);
        }
        self.jump(merge);
        self.enter(slow);
        self.line_dirty = dirty;
        self.materialize(ca, ta);
        self.materialize(cb, ta + 1);
        let d = self.tagged(
            H::Binary,
            &[addr(e), i64::from(ta), i64::from(ta + 1), i64::from(dst)],
            dst,
        );
        if let CV::D { tag, bits, .. } = d {
            self.b.def_var(tag_v, tag);
            self.b.def_var(bits_v, bits);
        }
        self.jump(merge);
        self.b.seal_block(merge);
        self.join(merge);
        CV::D {
            tag: self.b.use_var(tag_v),
            bits: self.b.use_var(bits_v),
            temp: dst,
            full: false,
        }
    }

    fn scalar_inner(&mut self, e: &Expr, k: Kind) -> Value {
        match e {
            Expr::Const(LsValue::Int(i)) => {
                self.cov.native += 1;
                self.iconst(*i)
            }
            Expr::Const(LsValue::Real(r)) => {
                self.cov.native += 1;
                self.b.ins().f64const(*r)
            }
            Expr::Const(LsValue::Bool(x)) => {
                self.cov.native += 1;
                self.b.ins().iconst(types::I8, i64::from(*x))
            }
            Expr::IsNullFalse => {
                self.cov.native += 1;
                self.b.ins().iconst(types::I8, 0)
            }
            Expr::Local(s) => {
                self.cov.native += 1;
                let (v, _) = self.native(*s).expect("native slot");
                self.b.use_var(v)
            }
            Expr::Unary(UnOp::Not, x) => {
                self.cov.native += 1;
                let (c, held) = self.cond(x);
                if let Some(h) = held {
                    self.drop_held_one(h);
                }
                self.b.ins().bxor_imm_s(c, 1)
            }
            Expr::Unary(UnOp::Neg, x) => {
                self.cov.native += 1;
                let v = self.scalar(x);
                if k == Kind::Real {
                    self.b.ins().fneg(v)
                } else {
                    self.b.ins().ineg(v)
                }
            }
            Expr::Unary(UnOp::BitNot, x) => {
                self.cov.native += 1;
                let v = self.scalar(x);
                self.b.ins().bnot(v)
            }
            Expr::Binary(op, a, b) => {
                if analysis::bool_op(*op) {
                    return self.bool_binary(e, *op, a, b);
                }
                let (ka, kb) = (self.kind(a), self.kind(b));
                let x = self.scalar(a);
                let y = self.scalar(b);
                self.arith(*op, x, ka, y, kb)
            }
            Expr::Ternary(c, a, b) => {
                self.cov.native += 1;
                let (cv, held) = self.cond(c);
                if let Some(h) = held {
                    self.held.push(h);
                }
                let r = self.b.declare_var(cl_type(k));
                let then = self.b.create_block();
                let els = self.b.create_block();
                let merge = self.b.create_block();
                self.b.ins().brif(cv, then, &[], els, &[]);
                let dirty = self.line_dirty;
                self.enter(then);
                let x = self.scalar(a);
                self.b.def_var(r, x);
                self.jump(merge);
                self.enter(els);
                self.line_dirty = dirty;
                let y = self.scalar(b);
                self.b.def_var(r, y);
                self.jump(merge);
                self.b.seal_block(merge);
                self.join(merge);
                if let Some(h) = held {
                    self.held.pop();
                    self.drop_held_one(h);
                }
                self.b.use_var(r)
            }
            Expr::Elvis(a, b) => {
                self.cov.native += 1;
                let r = self.b.declare_var(cl_type(k));
                let x = self.scalar(a);
                self.b.def_var(r, x);
                let c = self.truth(Self::static_cv(x, k));
                let els = self.b.create_block();
                let merge = self.b.create_block();
                self.b.ins().brif(c, merge, &[], els, &[]);
                self.enter(els);
                let y = self.scalar(b);
                self.b.def_var(r, y);
                self.jump(merge);
                self.b.seal_block(merge);
                self.join(merge);
                self.b.use_var(r)
            }
            Expr::Coalesce(a, _)
            | Expr::Left(a)
            | Expr::Required(a)
            | Expr::NonNull(a, _)
            | Expr::Low64(a) => self.scalar(a),
            Expr::And(a, b) | Expr::Or(a, b) => {
                self.cov.native += 1;
                let is_and = matches!(e, Expr::And(..));
                let r = self.b.declare_var(types::I8);
                let (ca, held_a) = self.cond(a);
                if let Some(h) = held_a {
                    self.held.push(h);
                }
                self.b.def_var(r, ca);
                let second = self.b.create_block();
                let merge = self.b.create_block();
                if is_and {
                    self.b.ins().brif(ca, second, &[], merge, &[]);
                } else {
                    self.b.ins().brif(ca, merge, &[], second, &[]);
                }
                self.enter(second);
                let (cb, held_b) = self.cond(b);
                if let Some(h) = held_b {
                    self.drop_held_one(h);
                }
                self.b.def_var(r, cb);
                self.jump(merge);
                self.b.seal_block(merge);
                self.join(merge);
                if let Some(h) = held_a {
                    self.held.pop();
                    self.drop_held_one(h);
                }
                self.b.use_var(r)
            }
            Expr::Charge(x, n) => {
                let v = self.scalar(x);
                self.charge(*n);
                v
            }
            Expr::Cast(x, conv) => {
                self.cov.native += 1;
                self.converted(x, conv, k)
            }
            Expr::Assign(p, v) => {
                self.cov.native += 1;
                let Place::Local(s, conv) = &**p else {
                    return self.via_dynamic(e, k);
                };
                let (var, sk) = self.native(*s).expect("native slot");
                let x = self.converted(v, conv, sk);
                self.b.def_var(var, x);
                x
            }
            Expr::Compound(op, p, v) => {
                self.cov.native += 1;
                let Place::Local(s, _) = &**p else {
                    return self.via_dynamic(e, k);
                };
                let (var, sk) = self.native(*s).expect("native slot");
                let old = self.b.use_var(var);
                let kv = self.kind(v);
                let x = self.scalar(v);
                let bop = analysis::assign_binop(*op).unwrap_or(BinOp::Add);
                let kr = analysis::binary_kind(bop, sk, kv);
                let r = self.arith(bop, old, sk, x, kv);
                let stored = self.conv_scalar(r, kr, sk);
                self.b.def_var(var, stored);
                stored
            }
            Expr::IncDec { place, inc, prefix } => {
                self.cov.native += 1;
                let Place::Local(s, conv) = &**place else {
                    return self.via_dynamic(e, k);
                };
                let (var, sk) = self.native(*s).expect("native slot");
                let old = self.b.use_var(var);
                let d: i64 = if *inc { 1 } else { -1 };
                let new = if sk == Kind::Real {
                    let one = self.b.ins().f64const(d as f64);
                    self.b.ins().fadd(old, one)
                } else {
                    self.b.ins().iadd_imm_s(old, d)
                };
                self.b.def_var(var, new);
                if *prefix {
                    new
                } else if matches!(conv, Conv::Int(_) | Conv::Real(_)) || sk == Kind::Int {
                    old
                } else {
                    let one = self.b.ins().f64const(d as f64);
                    self.b.ins().fsub(new, one)
                }
            }
            _ => self.via_dynamic(e, k),
        }
    }

    /// A scalar computed as a dynamic value of a known kind.
    fn via_dynamic(&mut self, e: &Expr, k: Kind) -> Value {
        let t = self.alloc(1);
        let cv = self.dynamic(e, t);
        self.unbox(cv, k)
    }

    fn fallback(&mut self, e: &Expr, dst: u32) -> CV {
        self.cov.interpreted += count_expr(e);
        self.tagged(H::Eval, &[addr(e), i64::from(dst)], dst)
    }

    fn null_cv(&mut self, dst: u32) -> CV {
        CV::D {
            tag: self.tag_const(TAG_NULL),
            bits: self.iconst(0),
            temp: dst,
            full: false,
        }
    }

    fn ref_cv(&mut self, dst: u32) -> CV {
        CV::D {
            tag: self.tag_const(TAG_REF),
            bits: self.iconst(0),
            temp: dst,
            full: true,
        }
    }

    /// Evaluates `e` as a dynamic value (whatever its kind).
    fn dynamic(&mut self, e: &Expr, dst: u32) -> CV {
        if analysis::expr_fallback(e) {
            return self.fallback(e, dst);
        }
        let d = i64::from(dst);
        match e {
            Expr::Const(LsValue::Null) => self.null_cv(dst),
            Expr::Local(s) | Expr::Boxed(s) => match self.rep(*s) {
                Rep::Dyn(..) => self.read_dyn(*s, dst),
                Rep::Native(v, k) => {
                    let x = self.b.use_var(v);
                    Self::static_cv(x, k)
                }
                Rep::Frame => {
                    if dst == NO_TEMP {
                        return self.null_cv(dst);
                    }
                    self.tagged(H::Local, &[*s as i64, d], dst)
                }
            },
            Expr::Global(g) => {
                if dst == NO_TEMP {
                    return self.null_cv(dst);
                }
                if let Some(lay) = self.lay {
                    self.cov.native += 1;
                    let base = self.ctx_word(native::CTX_GLOBALS);
                    let src = self
                        .b
                        .ins()
                        .iadd_imm_s(base, *g as i64 * native::VALUE_SIZE);
                    let (tag, bits) = self.copy_into(lay, src, dst);
                    return CV::D {
                        tag,
                        bits,
                        temp: dst,
                        full: true,
                    };
                }
                self.tagged(H::Global, &[*g as i64, d], dst)
            }
            Expr::Unary(op @ (UnOp::Neg | UnOp::BitNot), x) => {
                let t = self.alloc(1);
                let cx = self.expr(x, t);
                self.unary_dyn(e, *op, cx, t, dst)
            }
            Expr::Member(x, ..) => {
                let (code, idx) = self.operand(x);
                self.field_read(e, code, idx, dst, false)
            }
            Expr::ThisField(_) => {
                let code = self.iconst(2);
                let idx = self.iconst(0);
                self.field_read(e, code, idx, dst, true)
            }
            Expr::Static(..) => self.static_read(e, dst),
            Expr::This => match self.lay {
                Some(lay) if dst != NO_TEMP => {
                    self.cov.native += 1;
                    let this = self.ctx_word(native::CTX_THIS);
                    let (tag, bits) = self.copy_into(lay, this, dst);
                    CV::D {
                        tag,
                        bits,
                        temp: dst,
                        full: true,
                    }
                }
                _ => self.fallback(e, dst),
            },
            Expr::Unary(_, x)
            | Expr::Required(x)
            | Expr::Cast(x, _)
            | Expr::Low64(x)
            | Expr::Unbox(x, _)
            | Expr::As(x, _)
            | Expr::ArgCast(x, ..)
            | Expr::CheckElem(x, _)
            | Expr::NonNull(x, _) => {
                let t = self.alloc(1);
                self.value(x, t);
                self.tagged(H::Post1, &[addr(e), i64::from(t), d], dst)
            }
            Expr::Left(x) => self.expr(x, dst),
            Expr::Charge(x, n) => {
                let cv = self.expr(x, dst);
                self.charge(*n);
                cv
            }
            Expr::Binary(op, a, b) => {
                if analysis::bool_op(*op) {
                    let r = self.bool_binary(e, *op, a, b);
                    return CV::B(r);
                }
                self.arith_dyn(e, *op, a, b, dst)
            }
            Expr::Index(o, k, _, check) => {
                let (code, idx) = if no_writes(k) {
                    self.operand(o)
                } else {
                    let t = self.alloc(1);
                    self.value(o, t);
                    (self.iconst(0), self.iconst(i64::from(t)))
                };
                let key = if self.kind(k) == Kind::Int {
                    IndexKey::Int(self.scalar(k))
                } else {
                    let t = self.alloc(1);
                    let mark = self.top;
                    let ck = self.expr(k, t);
                    self.top = mark;
                    IndexKey::Value(ck, t)
                };
                self.index_read(e, code, idx, key, check, dst)
            }
            Expr::Array(xs) | Expr::LegacyArray(xs) => {
                let n = xs.len() as u32;
                let t0 = self.alloc(n);
                for (i, x) in xs.iter().enumerate() {
                    self.value(x, t0 + i as u32);
                }
                let legacy = i64::from(matches!(e, Expr::LegacyArray(_)));
                self.checked(H::Array, &[i64::from(t0), i64::from(n), legacy, d]);
                self.ref_cv(dst)
            }
            Expr::LegacyMap(es) => {
                let n = es.len() as u32;
                let t0 = self.alloc(2 * n);
                for (i, (k, v)) in es.iter().enumerate() {
                    self.value(k, t0 + 2 * i as u32);
                    self.value(v, t0 + 2 * i as u32 + 1);
                }
                self.checked(H::LegacyMap, &[i64::from(t0), i64::from(n), d]);
                self.ref_cv(dst)
            }
            Expr::Map(es) => {
                let w = if dst == NO_TEMP { self.alloc(1) } else { dst };
                self.checked(H::MapNew, &[i64::from(w)]);
                for (k, v) in es {
                    let mark = self.top;
                    let t = self.alloc(2);
                    self.value(k, t);
                    self.value(v, t + 1);
                    self.checked(
                        H::MapInsert,
                        &[i64::from(w), i64::from(t), i64::from(t + 1)],
                    );
                    self.top = mark;
                }
                if dst == NO_TEMP {
                    self.n_drop(w);
                }
                self.ref_cv(dst)
            }
            Expr::Object(fs) => {
                let w = if dst == NO_TEMP { self.alloc(1) } else { dst };
                self.checked(H::ObjectNew, &[i64::from(w)]);
                for (name, x) in fs {
                    let mark = self.top;
                    let t = self.alloc(1);
                    self.value(x, t);
                    self.charge(1);
                    self.checked(H::ObjectSet, &[addr(name), i64::from(w), i64::from(t)]);
                    self.top = mark;
                }
                if dst == NO_TEMP {
                    self.n_drop(w);
                }
                self.ref_cv(dst)
            }
            Expr::Coalesce(a, b) | Expr::Elvis(a, b) => {
                let coalesce = matches!(e, Expr::Coalesce(..));
                let ta = self.alloc(1);
                let ca = self.expr(a, ta);
                let keep_a = if coalesce {
                    let tag = self.tag_of(ca);
                    self.b
                        .ins()
                        .icmp_imm_s(IntCC::NotEqual, tag, i64::from(TAG_NULL))
                } else {
                    self.truth(ca)
                };
                let tag_v = self.b.declare_var(types::I32);
                let bits_v = self.b.declare_var(types::I64);
                let keep = self.b.create_block();
                let other = self.b.create_block();
                let merge = self.b.create_block();
                self.b.ins().brif(keep_a, keep, &[], other, &[]);
                let dirty = self.line_dirty;
                self.enter(keep);
                let (tg, bt) = self.dyn_parts(ca, dst);
                self.b.def_var(tag_v, tg);
                self.b.def_var(bits_v, bt);
                self.jump(merge);
                self.enter(other);
                self.line_dirty = dirty;
                let tb = self.alloc(1);
                let cb = self.expr(b, tb);
                let (tg, bt) = self.dyn_parts(cb, dst);
                self.b.def_var(tag_v, tg);
                self.b.def_var(bits_v, bt);
                if let Some(h) = Self::held_of(ca, ta) {
                    self.drop_held_one(h);
                }
                self.jump(merge);
                self.b.seal_block(merge);
                self.join(merge);
                CV::D {
                    tag: self.b.use_var(tag_v),
                    bits: self.b.use_var(bits_v),
                    temp: dst,
                    full: false,
                }
            }
            Expr::Ternary(c, a, b) => {
                let (cv, held) = self.cond(c);
                if let Some(h) = held {
                    self.held.push(h);
                }
                let tag_v = self.b.declare_var(types::I32);
                let bits_v = self.b.declare_var(types::I64);
                let then = self.b.create_block();
                let els = self.b.create_block();
                let merge = self.b.create_block();
                self.b.ins().brif(cv, then, &[], els, &[]);
                let dirty = self.line_dirty;
                self.enter(then);
                let t = self.alloc(1);
                let ca = self.expr(a, t);
                let (tg, bt) = self.dyn_parts(ca, dst);
                self.b.def_var(tag_v, tg);
                self.b.def_var(bits_v, bt);
                self.jump(merge);
                self.enter(els);
                self.line_dirty = dirty;
                let cb = self.expr(b, t);
                let (tg, bt) = self.dyn_parts(cb, dst);
                self.b.def_var(tag_v, tg);
                self.b.def_var(bits_v, bt);
                self.jump(merge);
                self.b.seal_block(merge);
                self.join(merge);
                if let Some(h) = held {
                    self.held.pop();
                    self.drop_held_one(h);
                }
                CV::D {
                    tag: self.b.use_var(tag_v),
                    bits: self.b.use_var(bits_v),
                    temp: dst,
                    full: false,
                }
            }
            Expr::Assign(p, v) => self.assign(p, v, dst),
            Expr::Compound(op, p, v) => match &**p {
                Place::Local(s, _) if matches!(self.rep(*s), Rep::Dyn(..)) => {
                    self.compound_dyn(e, *op, *s, v, dst)
                }
                _ => self.compound(e, p, v, dst),
            },
            Expr::IncDec { place, inc, prefix } => match &**place {
                Place::Index(o, k, ..) => {
                    let t = self.alloc(2);
                    self.value(o, t);
                    self.value(k, t + 1);
                    self.tagged(
                        H::IncDecObj,
                        &[addr(e), i64::from(t), i64::from(t + 1), d],
                        dst,
                    )
                }
                Place::Member(o, _) => {
                    let t = self.alloc(1);
                    self.value(o, t);
                    self.tagged(
                        H::IncDecObj,
                        &[addr(e), i64::from(t), i64::from(NO_TEMP), d],
                        dst,
                    )
                }
                Place::Local(s, _) if matches!(self.rep(*s), Rep::Dyn(..)) => {
                    self.incdec_dyn(e, *s, *inc, *prefix, dst)
                }
                _ => self.fallback(e, dst),
            },
            Expr::Call(callee, args) => self.call_expr(callee, args, dst),
            _ => self.fallback(e, dst),
        }
    }

    fn unary_dyn(&mut self, e: &Expr, op: UnOp, cx: CV, t: u32, dst: u32) -> CV {
        self.cov.native += 1;
        let tag_v = self.b.declare_var(types::I32);
        let bits_v = self.b.declare_var(types::I64);
        let tag = self.tag_of(cx);
        let bits = self.bits_any(cx);
        let is_int = self.is_tag(tag, TAG_INT);
        let ok = if op == UnOp::Neg {
            let is_real = self.is_tag(tag, TAG_REAL);
            self.b.ins().bor(is_int, is_real)
        } else {
            is_int
        };
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let merge = self.b.create_block();
        self.b.ins().brif(ok, fast, &[], slow, &[]);
        let dirty = self.line_dirty;
        self.enter(fast);
        let r = if op == UnOp::Neg {
            let ri = self.b.ins().ineg(bits);
            let f = self.f64_of_bits(bits);
            let nf = self.b.ins().fneg(f);
            let rf = self.bits_of_f64(nf);
            self.b.ins().select(is_int, ri, rf)
        } else {
            self.b.ins().bnot(bits)
        };
        self.b.def_var(tag_v, tag);
        self.b.def_var(bits_v, r);
        self.jump(merge);
        self.enter(slow);
        self.line_dirty = dirty;
        self.materialize(cx, t);
        let dv = self.tagged(H::Post1, &[addr(e), i64::from(t), i64::from(dst)], dst);
        if let CV::D { tag, bits, .. } = dv {
            self.b.def_var(tag_v, tag);
            self.b.def_var(bits_v, bits);
        }
        self.jump(merge);
        self.b.seal_block(merge);
        self.join(merge);
        CV::D {
            tag: self.b.use_var(tag_v),
            bits: self.b.use_var(bits_v),
            temp: dst,
            full: false,
        }
    }

    fn assign(&mut self, p: &Place, v: &Expr, dst: u32) -> CV {
        let d = i64::from(dst);
        match p {
            Place::Local(s, conv) if matches!(self.rep(*s), Rep::Dyn(..)) => {
                let t = self.alloc(1);
                let cv = self.expr(v, t);
                let cv = self.convert_dyn(cv, conv, t);
                self.store_dyn(*s, cv, t);
                if dst == NO_TEMP {
                    return self.null_cv(dst);
                }
                self.read_dyn(*s, dst)
            }
            Place::Index(o, k, ..) => {
                let t = self.alloc(3);
                self.value(o, t);
                self.value(k, t + 1);
                self.value(v, t + 2);
                self.tagged(
                    H::WriteObj,
                    &[addr(p), i64::from(t), i64::from(t + 1), i64::from(t + 2), d],
                    dst,
                )
            }
            Place::Member(o, _) => {
                let t = self.alloc(3);
                self.value(o, t);
                self.value(v, t + 1);
                self.field_write(p, Some(t), t + 1, t + 2, dst)
            }
            Place::ThisField(_) => {
                let t = self.alloc(2);
                self.value(v, t);
                self.field_write(p, None, t, t + 1, dst)
            }
            _ => {
                let t = self.alloc(1);
                self.value(v, t);
                self.tagged(H::Write, &[addr(p), i64::from(t), d], dst)
            }
        }
    }

    /// `o.name = v` (the object in temporary `to`) or `name = v` (a field of `this`, `to`
    /// `None`), the value in `tv`: stored in place when the site's cache holds the instance's
    /// class, the writing class and a tag of values stored as they are (the field found,
    /// plain and writable), else through the helper, which fills the cache. The value
    /// replaced is dropped (`scratch` holds it meanwhile), then the object.
    fn field_write(&mut self, p: &Place, to: Option<u32>, tv: u32, scratch: u32, dst: u32) -> CV {
        let cache = self.cache_value();
        let pv = self.node_value(NodeKind::Place, addr(p));
        let slow = |g: &mut Self| -> CV {
            let args = [
                pv,
                g.iconst(to.map_or(i64::from(NO_TEMP), i64::from)),
                g.iconst(i64::from(tv)),
                g.iconst(i64::from(dst)),
                cache,
            ];
            let tag = g.call_vals(H::WriteField, &args);
            g.tagged_result(tag.expect("tag"), dst)
        };
        let Some(lay) = self.lay else {
            self.cov.helper += 1;
            return slow(self);
        };
        self.cov.native += 1;
        let flags = MemFlagsData::trusted();
        let tag_v = self.b.declare_var(types::I32);
        let bits_v = self.b.declare_var(types::I64);
        let oa = match to {
            Some(t) => self.temp_addr_of(t),
            None => self.ctx_word(native::CTX_THIS),
        };
        let t = self.tag_at(oa);
        let is_inst = self
            .b
            .ins()
            .icmp_imm_s(IntCC::Equal, t, i64::from(LsValue::TAG_INSTANCE));
        let check = self.b.create_block();
        let fast = self.b.create_block();
        let slow_blk = self.b.create_block();
        let merge = self.b.create_block();
        self.b.ins().brif(is_inst, check, &[], slow_blk, &[]);
        let dirty = self.line_dirty;
        self.enter(check);
        let pa = self.b.ins().load(types::I64, flags, oa, native::PAYLOAD);
        let cls = self
            .b
            .ins()
            .load(types::I64, flags, pa, lay.rc_value + lay.inst_class);
        let cc = self
            .b
            .ins()
            .load(types::I64, flags, cache, native::CACHE_CLASS);
        let from = self.ctx_word(native::CTX_CLASS);
        let cf = self
            .b
            .ins()
            .load(types::I64, flags, cache, native::CACHE_FROM);
        let accept = self
            .b
            .ins()
            .load(types::I64, flags, cache, native::CACHE_ACCEPT);
        let va = self.temp_addr_of(tv);
        let vt = self.tag_at(va);
        let same_class = self.b.ins().icmp(IntCC::Equal, cls, cc);
        let same_from = self.b.ins().icmp(IntCC::Equal, from, cf);
        let any = self.b.ins().icmp_imm_s(IntCC::Equal, accept, 0xFF);
        let kept = self.b.ins().icmp(IntCC::Equal, accept, vt);
        let plain = self.b.ins().bor(any, kept);
        let ok = self.b.ins().band(same_class, same_from);
        let ok = self.b.ins().band(ok, plain);
        self.b.ins().brif(ok, fast, &[], slow_blk, &[]);
        self.enter(fast);
        let k = self
            .b
            .ins()
            .load(types::I64, flags, cache, native::CACHE_INDEX);
        let buf = self.b.ins().load(
            types::I64,
            flags,
            pa,
            lay.rc_value + lay.inst_fields + lay.vec_ptr,
        );
        let off = self.b.ins().imul_imm_s(k, native::VALUE_SIZE);
        let slot = self.b.ins().iadd(buf, off);
        // The value replaced goes to `scratch` (free: null), the new one into the field.
        let sa = self.temp_addr_of(scratch);
        for o in [0, native::PAYLOAD, native::PAYLOAD + 8] {
            let w = self.b.ins().load(types::I64, flags, slot, o);
            self.b.ins().store(flags, w, sa, o);
        }
        for o in [0, native::PAYLOAD, native::PAYLOAD + 8] {
            let w = self.b.ins().load(types::I64, flags, va, o);
            self.b.ins().store(flags, w, slot, o);
        }
        let z = self.b.ins().iconst(types::I8, 0);
        self.b.ins().store(flags, z, va, 0);
        let (tag, bits) = if dst == NO_TEMP {
            (self.tag_const(TAG_NULL), self.iconst(0))
        } else {
            self.copy_into(lay, slot, dst)
        };
        self.n_drop(scratch);
        if let Some(t) = to {
            self.n_drop(t);
        }
        self.b.def_var(tag_v, tag);
        self.b.def_var(bits_v, bits);
        self.jump(merge);
        self.b.switch_to_block(slow_blk);
        self.b.seal_block(slow_blk);
        self.line_dirty = dirty;
        if let CV::D { tag, bits, .. } = slow(self) {
            self.b.def_var(tag_v, tag);
            self.b.def_var(bits_v, bits);
        }
        self.jump(merge);
        self.b.seal_block(merge);
        self.join(merge);
        CV::D {
            tag: self.b.use_var(tag_v),
            bits: self.b.use_var(bits_v),
            temp: dst,
            full: true,
        }
    }

    fn compound(&mut self, e: &Expr, p: &Place, v: &Expr, dst: u32) -> CV {
        let d = i64::from(dst);
        match p {
            Place::Index(o, k, ..) => {
                let t = self.alloc(3);
                self.value(o, t);
                self.value(k, t + 1);
                self.value(v, t + 2);
                self.tagged(
                    H::CompoundObj,
                    &[addr(e), i64::from(t), i64::from(t + 1), i64::from(t + 2), d],
                    dst,
                )
            }
            Place::Member(o, _) => {
                let t = self.alloc(2);
                self.value(o, t);
                self.value(v, t + 1);
                self.tagged(
                    H::CompoundObj,
                    &[
                        addr(e),
                        i64::from(t),
                        i64::from(NO_TEMP),
                        i64::from(t + 1),
                        d,
                    ],
                    dst,
                )
            }
            _ => {
                let t = self.alloc(2);
                self.tagged(H::CompoundOld, &[addr(e), i64::from(t)], t);
                self.value(v, t + 1);
                self.tagged(
                    H::CompoundFinish,
                    &[addr(e), i64::from(t), i64::from(t + 1), d],
                    dst,
                )
            }
        }
    }

    /// `x op= v` on a dynamic slot.
    fn compound_dyn(
        &mut self,
        e: &Expr,
        op: leekscript_vm::ir::AssignOp,
        s: usize,
        v: &Expr,
        dst: u32,
    ) -> CV {
        let Rep::Dyn(tv, bv, st) = self.rep(s) else {
            unreachable!("dynamic slot");
        };
        self.cov.native += 1;
        let told = self.alloc(2);
        let tval = told + 1;
        // The old value is read before the right operand is evaluated.
        let old_tag = self.b.use_var(tv);
        let old_bits = self.b.use_var(bv);
        let old_ref = self.is_tag(old_tag, TAG_REF);
        self.when(old_ref, |g| {
            g.n_clone(st, told);
        });
        let old = CV::D {
            tag: old_tag,
            bits: old_bits,
            temp: told,
            full: false,
        };
        let cv = self.expr(v, tval);
        let bop = analysis::assign_binop(op);
        let int_only = matches!(
            bop,
            Some(
                BinOp::IntDiv
                    | BinOp::BitAnd
                    | BinOp::BitOr
                    | BinOp::BitXor
                    | BinOp::Shl
                    | BinOp::Shr
                    | BinOp::UShr
            )
        );
        let fast_ok = match bop {
            None => self.b.ins().iconst(types::I8, 0),
            Some(_) if int_only => {
                let a = self.is_int(old);
                let b = self.is_int(cv);
                self.b.ins().band(a, b)
            }
            Some(_) => {
                let a = self.is_num(old);
                let b = self.is_num(cv);
                self.b.ins().band(a, b)
            }
        };
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let merge = self.b.create_block();
        self.b.ins().brif(fast_ok, fast, &[], slow, &[]);
        let dirty = self.line_dirty;
        self.enter(fast);
        if let Some(bop) = bop {
            if int_only {
                let x = self.int_bits(old);
                let y = self.int_bits(cv);
                let r = self.int_op(bop, x, y);
                let t = self.tag_const(TAG_INT);
                self.b.def_var(tv, t);
                self.b.def_var(bv, r);
            } else if bop == BinOp::Div {
                let x = self.real_of(old);
                let y = self.real_of(cv);
                let r = self.b.ins().fdiv(x, y);
                let r = self.bits_of_f64(r);
                let t = self.tag_const(TAG_REAL);
                self.b.def_var(tv, t);
                self.b.def_var(bv, r);
            } else {
                let ia = self.is_int(old);
                let ib = self.is_int(cv);
                let both = self.b.ins().band(ia, ib);
                let ints = self.b.create_block();
                let reals = self.b.create_block();
                self.b.ins().brif(both, ints, &[], reals, &[]);
                self.enter(ints);
                let x = self.int_bits(old);
                let y = self.int_bits(cv);
                let r = self.int_op(bop, x, y);
                let t = self.tag_const(TAG_INT);
                self.b.def_var(tv, t);
                self.b.def_var(bv, r);
                self.jump(merge);
                self.enter(reals);
                let x = self.real_of(old);
                let y = self.real_of(cv);
                let r = self.real_op(bop, x, y);
                let r = self.bits_of_f64(r);
                let t = self.tag_const(TAG_REAL);
                self.b.def_var(tv, t);
                self.b.def_var(bv, r);
            }
        }
        self.jump(merge);
        self.enter(slow);
        self.line_dirty = dirty;
        self.materialize(old, told);
        self.materialize(cv, tval);
        let d = self.tagged(
            H::CompoundDyn,
            &[addr(e), i64::from(told), i64::from(tval), i64::from(st)],
            st,
        );
        if let CV::D { tag, bits, .. } = d {
            self.b.def_var(tv, tag);
            self.b.def_var(bv, bits);
        }
        self.jump(merge);
        self.b.seal_block(merge);
        self.join(merge);
        if dst == NO_TEMP {
            return self.null_cv(dst);
        }
        self.read_dyn(s, dst)
    }

    /// `x++` and the other forms on a dynamic slot.
    fn incdec_dyn(&mut self, e: &Expr, s: usize, inc: bool, prefix: bool, dst: u32) -> CV {
        let Rep::Dyn(tv, bv, st) = self.rep(s) else {
            unreachable!("dynamic slot");
        };
        self.cov.native += 1;
        let res_tag = self.b.declare_var(types::I32);
        let res_bits = self.b.declare_var(types::I64);
        let tag = self.b.use_var(tv);
        let bits = self.b.use_var(bv);
        let is_int = self.is_tag(tag, TAG_INT);
        let is_real = self.is_tag(tag, TAG_REAL);
        let ok = self.b.ins().bor(is_int, is_real);
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let merge = self.b.create_block();
        self.b.ins().brif(ok, fast, &[], slow, &[]);
        let dirty = self.line_dirty;
        self.enter(fast);
        let d: i64 = if inc { 1 } else { -1 };
        let ni = self.b.ins().iadd_imm_s(bits, d);
        let f = self.f64_of_bits(bits);
        let one = self.b.ins().f64const(d as f64);
        let nf = self.b.ins().fadd(f, one);
        let nfb = self.bits_of_f64(nf);
        let new = self.b.ins().select(is_int, ni, nfb);
        self.b.def_var(tv, tag);
        self.b.def_var(bv, new);
        let result = if prefix {
            new
        } else {
            // Untyped: the value is `new ∓ 1` (the old integer; the real rounded back).
            let back = self.b.ins().fsub(nf, one);
            let backb = self.bits_of_f64(back);
            self.b.ins().select(is_int, bits, backb)
        };
        self.b.def_var(res_tag, tag);
        self.b.def_var(res_bits, result);
        self.jump(merge);
        self.enter(slow);
        self.line_dirty = dirty;
        // The helper works on the slot's value in its temporary.
        let is_ref = self.is_tag(tag, TAG_REF);
        let not_ref = self.b.ins().bxor_imm_s(is_ref, 1);
        self.when(not_ref, |g| g.n_box(st, tag, bits));
        self.cov.helper += 1;
        let status = self
            .call(H::IncDecDyn, &[addr(e), i64::from(st), i64::from(dst)])
            .expect("status");
        self.check(status);
        let rt = self.call_out_tag(0);
        let rb = self.out_load(1);
        let nt = self.call_out_tag(2);
        let nb = self.out_load(3);
        self.b.def_var(tv, nt);
        self.b.def_var(bv, nb);
        self.b.def_var(res_tag, rt);
        self.b.def_var(res_bits, rb);
        self.jump(merge);
        self.b.seal_block(merge);
        self.join(merge);
        CV::D {
            tag: self.b.use_var(res_tag),
            bits: self.b.use_var(res_bits),
            temp: dst,
            full: false,
        }
    }

    /// `abs`, `min` and `max` on numbers and `count` on an array, natively: on these the
    /// library functions only compute (no charge of their own, no log, no error); any other
    /// argument goes through the library. `None`: not one of them.
    fn builtin(&mut self, callee: &Callee, def: &FnDef, args: &[Expr], dst: u32) -> Option<CV> {
        if self.legacy && def.legacy.is_some() {
            return None;
        }
        match (def.name, args.len()) {
            ("abs", 1) | ("min", 2) | ("max", 2) => {
                Some(self.math_builtin(callee, def.name, args, dst))
            }
            ("count", 1) if self.lay.is_some() => Some(self.count_builtin(callee, &args[0], dst)),
            _ => None,
        }
    }

    /// `abs(x)`, `min(a, b)`, `max(a, b)`: integers stay integers, a real operand makes the
    /// result a real (Java's `Math.min` / `Math.max` on reals: NaN wins, `-0.0 < 0.0`).
    fn math_builtin(&mut self, callee: &Callee, name: &str, args: &[Expr], dst: u32) -> CV {
        let n = args.len() as u32;
        let t0 = self.alloc(n);
        let cvs: Vec<CV> = args
            .iter()
            .enumerate()
            .map(|(i, a)| self.expr(a, t0 + i as u32))
            .collect();
        self.cov.native += 1;
        let compute = |g: &mut Self| -> (Value, Value) {
            let (int, ri, rf) = if name == "abs" {
                let c = cvs[0];
                let int = g.is_int(c);
                let x = g.int_bits(c);
                let ri = g.b.ins().iabs(x);
                let f = g.real_of(c);
                let rf = g.b.ins().fabs(f);
                (int, ri, rf)
            } else {
                let (a, b) = (cvs[0], cvs[1]);
                let ia = g.is_int(a);
                let ib = g.is_int(b);
                let int = g.b.ins().band(ia, ib);
                let x = g.int_bits(a);
                let y = g.int_bits(b);
                let ri = if name == "min" {
                    g.b.ins().smin(x, y)
                } else {
                    g.b.ins().smax(x, y)
                };
                let fx = g.real_of(a);
                let fy = g.real_of(b);
                let m = if name == "min" {
                    g.b.ins().fmin(fx, fy)
                } else {
                    g.b.ins().fmax(fx, fy)
                };
                let nan = g.b.ins().fcmp(FloatCC::Unordered, fx, fy);
                let q = g.b.ins().f64const(f64::NAN);
                (int, ri, g.b.ins().select(nan, q, m))
            };
            let fb = g.bits_of_f64(rf);
            let bits = g.b.ins().select(int, ri, fb);
            let ti = g.tag_const(TAG_INT);
            let tr = g.tag_const(TAG_REAL);
            (g.b.ins().select(int, ti, tr), bits)
        };
        // Static numbers: no other case.
        if cvs.iter().all(|c| matches!(c, CV::I(_) | CV::F(_))) {
            let (tag, bits) = compute(self);
            return CV::D {
                tag,
                bits,
                temp: dst,
                full: false,
            };
        }
        let tag_v = self.b.declare_var(types::I32);
        let bits_v = self.b.declare_var(types::I64);
        let mut ok = self.b.ins().iconst(types::I8, 1);
        for &c in &cvs {
            let num = self.is_num(c);
            ok = self.b.ins().band(ok, num);
        }
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let merge = self.b.create_block();
        self.b.ins().brif(ok, fast, &[], slow, &[]);
        let dirty = self.line_dirty;
        self.enter(fast);
        let (tag, bits) = compute(self);
        self.b.def_var(tag_v, tag);
        self.b.def_var(bits_v, bits);
        self.jump(merge);
        self.enter(slow);
        self.line_dirty = dirty;
        for (i, &c) in cvs.iter().enumerate() {
            self.materialize(c, t0 + i as u32);
        }
        let d = self.tagged(
            H::CallSystem,
            &[addr(callee), i64::from(t0), i64::from(n), i64::from(dst)],
            dst,
        );
        if let CV::D { tag, bits, .. } = d {
            self.b.def_var(tag_v, tag);
            self.b.def_var(bits_v, bits);
        }
        self.jump(merge);
        self.b.seal_block(merge);
        self.join(merge);
        CV::D {
            tag: self.b.use_var(tag_v),
            bits: self.b.use_var(bits_v),
            temp: dst,
            full: false,
        }
    }

    /// `count(a)`: the length of an array read in place (the argument dropped after, as the
    /// call drops it).
    fn count_builtin(&mut self, callee: &Callee, arg: &Expr, dst: u32) -> CV {
        let lay = self.lay.expect("runtime layout");
        let t0 = self.alloc(1);
        let c = self.expr(arg, t0);
        self.cov.native += 1;
        let tag = self.tag_of(c);
        let is_ref = self.is_tag(tag, TAG_REF);
        let ta = self.temp_addr_of(t0);
        let t = self.tag_at(ta);
        let is_array = self
            .b
            .ins()
            .icmp_imm_s(IntCC::Equal, t, i64::from(LsValue::TAG_ARRAY));
        let ok = self.b.ins().band(is_ref, is_array);
        let tag_v = self.b.declare_var(types::I32);
        let bits_v = self.b.declare_var(types::I64);
        let fast = self.b.create_block();
        let slow = self.b.create_block();
        let merge = self.b.create_block();
        self.b.ins().brif(ok, fast, &[], slow, &[]);
        let dirty = self.line_dirty;
        self.enter(fast);
        let flags = MemFlagsData::trusted();
        let p = self.b.ins().load(types::I64, flags, ta, native::PAYLOAD);
        let vec = lay.rc_value + lay.array_items;
        let len = self.b.ins().load(types::I64, flags, p, vec + lay.vec_len);
        self.n_drop(t0);
        let ti = self.tag_const(TAG_INT);
        self.b.def_var(tag_v, ti);
        self.b.def_var(bits_v, len);
        self.jump(merge);
        self.enter(slow);
        self.line_dirty = dirty;
        self.materialize(c, t0);
        let d = self.tagged(
            H::CallSystem,
            &[addr(callee), i64::from(t0), 1, i64::from(dst)],
            dst,
        );
        if let CV::D { tag, bits, .. } = d {
            self.b.def_var(tag_v, tag);
            self.b.def_var(bits_v, bits);
        }
        self.jump(merge);
        self.b.seal_block(merge);
        self.join(merge);
        CV::D {
            tag: self.b.use_var(tag_v),
            bits: self.b.use_var(bits_v),
            temp: dst,
            full: false,
        }
    }

    fn call_expr(&mut self, callee: &Callee, args: &[Expr], dst: u32) -> CV {
        if let Callee::System(def) | Callee::Namespace(def) = callee
            && let Some(cv) = self.builtin(callee, def, args, dst)
        {
            return cv;
        }
        let (mut pre, mut pre2) = (NO_TEMP, NO_TEMP);
        let mut skip: Option<(Block, Variable, Variable)> = None;
        match callee {
            Callee::Value(x) => {
                pre = self.alloc(1);
                self.value(x, pre);
            }
            Callee::Method(o, _, _, optional, _) => {
                pre = self.alloc(1);
                let co = self.expr(o, pre);
                self.materialize(co, pre);
                if *optional {
                    let tag_v = self.b.declare_var(types::I32);
                    let bits_v = self.b.declare_var(types::I64);
                    let z = self.tag_const(TAG_NULL);
                    self.b.def_var(tag_v, z);
                    let z = self.iconst(0);
                    self.b.def_var(bits_v, z);
                    let tag = self.tag_of(co);
                    let n = self.is_tag(tag, TAG_NULL);
                    let go = self.b.create_block();
                    let merge = self.b.create_block();
                    self.b.ins().brif(n, merge, &[], go, &[]);
                    self.enter(go);
                    skip = Some((merge, tag_v, bits_v));
                }
            }
            Callee::Index(o, k) => {
                pre = self.alloc(2);
                pre2 = pre + 1;
                self.value(o, pre);
                self.value(k, pre2);
            }
            _ => {}
        }
        let n = args.len() as u32;
        let t0 = self.alloc(n);
        for (i, a) in args.iter().enumerate() {
            self.value(a, t0 + i as u32);
        }
        // Calls by name: one helper per kind of callee; methods with the call site's cache.
        let by_name = match callee {
            Callee::System(_) | Callee::Namespace(_) => Some(H::CallSystem),
            Callee::Host(_) => Some(H::CallHost),
            Callee::User(_) => Some(H::CallUser),
            _ => None,
        };
        if let Some(hlp) = by_name {
            // A user function by its index, a host function by its id, other callees by their
            // node.
            let what = match callee {
                Callee::User(func) => *func as i64,
                Callee::Host(id) => i64::from(id.0),
                _ => addr(callee),
            };
            return self.tagged(
                hlp,
                &[what, i64::from(t0), i64::from(n), i64::from(dst)],
                dst,
            );
        }
        if matches!(callee, Callee::ThisMethod(..) | Callee::Method(..)) {
            self.cov.helper += 1;
            let method = matches!(callee, Callee::Method(..));
            let cv = self.node_value(NodeKind::Callee, addr(callee));
            let cache = self.cache_value();
            let mut vals = vec![cv];
            if method {
                vals.push(self.iconst(i64::from(pre)));
            }
            for x in [i64::from(t0), i64::from(n), i64::from(dst)] {
                vals.push(self.iconst(x));
            }
            vals.push(cache);
            let hlp = if method { H::CallMethod } else { H::CallThis };
            let status = self.call_vals(hlp, &vals).expect("status");
            let r = self.tagged_result(status, dst);
            return self.after_call(r, skip, dst);
        }
        let r = self.tagged(
            H::Call,
            &[
                addr(callee),
                i64::from(pre),
                i64::from(pre2),
                i64::from(t0),
                i64::from(n),
                i64::from(dst),
            ],
            dst,
        );
        self.after_call(r, skip, dst)
    }

    /// The value of a call, joined with `null` when a `?.` call was skipped.
    fn after_call(&mut self, r: CV, skip: Option<(Block, Variable, Variable)>, dst: u32) -> CV {
        let Some((merge, tag_v, bits_v)) = skip else {
            return r;
        };
        if let CV::D { tag, bits, .. } = r {
            self.b.def_var(tag_v, tag);
            self.b.def_var(bits_v, bits);
        }
        let dirty = self.line_dirty;
        self.jump(merge);
        self.b.seal_block(merge);
        self.join(merge);
        self.line_dirty |= dirty;
        CV::D {
            tag: self.b.use_var(tag_v),
            bits: self.b.use_var(bits_v),
            temp: dst,
            full: false,
        }
    }
}

/// Whether evaluating `e` cannot store into a local of the running body.
fn no_writes(e: &Expr) -> bool {
    if matches!(
        e,
        Expr::Assign(..) | Expr::Compound(..) | Expr::IncDec { .. } | Expr::CoalesceAssign(..)
    ) {
        return false;
    }
    let mut ok = true;
    analysis::expr_children(e, &mut |c| ok &= no_writes(c));
    ok
}

fn count_expr(e: &Expr) -> usize {
    let mut n = 1;
    analysis::expr_children(e, &mut |c| n += count_expr(c));
    n
}

fn count_stmt(s: &Stmt) -> usize {
    let mut n = 1;
    let mut exprs: Vec<&Expr> = Vec::new();
    let mut stmts: Vec<&Stmt> = Vec::new();
    analysis::stmt_children(s, &mut |e| exprs.push(e), &mut |st| stmts.push(st));
    for e in exprs {
        n += count_expr(e);
    }
    for st in stmts {
        n += count_stmt(st);
    }
    n
}
