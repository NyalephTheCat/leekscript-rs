//! A Cranelift JIT for LeekScript (unofficial, clean-room), bit-for-bit equivalent to the
//! reference interpreter of `leekscript-vm`: same results, errors, operation counts, RAM
//! accounting and logs.
//!
//! The JIT compiles the lowered [`ir`](leekscript_vm::ir) of each function body to native code
//! and plugs into an [`Ai`] as its [`Backend`]: the interpreter keeps performing calls (entry
//! charges, argument conversions, call depth and `STACKOVERFLOW`, traces) and the backend runs
//! the bodies. A call into a compiled body takes a short path: each body's [`BodyLayout`]
//! tells the interpreter where it reads its parameters (bound straight into its temporaries,
//! conversions skipped for values they keep as they are), how many frame slots it uses and
//! which locals it keeps itself (dropped with the frame). Within a body:
//!
//! * native: control flow, the static operation charges (inline add and limit check where the
//!   interpreter checks), statement positions, locals proven to always hold an integer, a real
//!   or a boolean (in registers), other plain locals as a run-time tag and 64 bits (only
//!   non-scalar values live in a value temporary), and the arithmetic, comparisons, `null`
//!   tests and truthiness whenever the operands' tags are scalar;
//! * in place, on the runtime's values (their layout measured once and checked; reference
//!   counts updated as clones and drops would, the last reference always dropped by a
//!   helper, out of the straight-line code): the value temporaries (storing scalars, moves, copies, drops, parameters,
//!   results of helpers, the returned value), instance field reads and writes through a
//!   per-site inline cache (`o.name` and fields of `this`), array element reads with an
//!   integer key in range, global, static field and `this` reads, walks of arrays in
//!   `for … in`, the recorded statement position, and the library's `abs`, `min` and `max` on
//!   numbers and `count` on an array; their other cases go through the helpers;
//! * through runtime helpers, one IR node at a time: everything else (other member and
//!   element accesses, calls, conversions, literals, stores into the frame, globals and
//!   objects, other `for … in` walks, non-numeric operators): the interpreter's own
//!   operations on value temporaries that drop their values exactly when the interpreter
//!   does, so results, charges and RAM accounting are the same; calls by name of library,
//!   host and user functions (by id and by index) and of methods, and calls of static
//!   methods `C.m(…)`, take their arguments in place, through one helper per kind of
//!   callee, methods through a per-site cache of the method found;
//! * handed whole to the interpreter: the few constructs not compiled (`switch`, `match`,
//!   closure creation, string templates, slices, set and interval literals, `??=`, captured
//!   declarations).
//!
//! Versions 2 to 5 are compiled; version 1 programs (cell model) run interpreted.
//!
//! The same code generator also compiles ahead of time into object files ([`aot`]), for the
//! compiled AI plugins of `leekscript-aot`.
//!
//! ```
//! use leekscript_vm::RunOptions;
//!
//! let out = leekscript_jit::run(
//!     "var s = 0 for (var i = 0; i < 10; i++) { s += i } return s",
//!     &RunOptions::default(),
//! );
//! assert_eq!(out.result.as_deref(), Some("45"));
//! ```

use std::rc::Rc;

use cranelift_jit::JITModule;
use leekscript_host::HostManifest;
use leekscript_runtime::RuntimeError;
use leekscript_vm::ir::{FuncIdx, Program};
use leekscript_vm::{
    Ai, AiOptions, Backend, Body, BodyLayout, Compiled, Exit, HostFunctions, NoHost, NotCompiled,
    RunOptions, RunOutcome,
};

mod analysis;
pub mod aot;
mod codegen;
mod helpers;
mod native;

pub use native::{FieldCache, NativeCtx};

pub use codegen::Coverage;

/// How an AI runs its function bodies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExecMode {
    /// The tree-walking interpreter.
    #[default]
    Interp,
    /// Native code (falls back to the interpreter where it does not apply).
    Jit,
}

impl ExecMode {
    /// Instantiates a compiled program in this mode.
    pub fn ai(self, compiled: &Compiled, options: &AiOptions) -> Result<Ai, NotCompiled> {
        let mut ai = Ai::new(compiled, options)?;
        if self == ExecMode::Jit {
            ai.set_backend(backend(compiled));
        }
        Ok(ai)
    }
}

/// The signature of a compiled body.
type Entry = extern "C" fn(*mut u8, *mut i64, *mut i64, *const NativeCtx) -> i32;

/// A compiled body.
struct CompiledFn {
    entry: *const u8,
    layout: BodyLayout,
    /// Inline caches the code refers to (kept alive with it; boxed: their addresses are
    /// baked into the code).
    #[allow(clippy::vec_box)]
    _caches: Vec<Box<FieldCache>>,
}

/// The native code of a program.
pub struct JitProgram {
    funcs: Vec<Option<CompiledFn>>,
    coverage: Coverage,
    compiled: usize,
    module: Option<JITModule>,
    /// The program the code was generated from: compiled code refers to its nodes.
    program: Rc<Program>,
}

impl std::fmt::Debug for JitProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JitProgram")
            .field("functions", &self.funcs.len())
            .field("compiled", &self.compiled)
            .field("coverage", &self.coverage)
            .finish_non_exhaustive()
    }
}

/// Why a program could not be compiled.
#[derive(Debug)]
pub enum JitError {
    /// Version 1 programs are interpreted (cell model).
    Version1,
    /// The code generator failed.
    Codegen(String),
}

impl std::fmt::Display for JitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JitError::Version1 => f.write_str("version 1 programs are interpreted"),
            JitError::Codegen(e) => write!(f, "code generation failed: {e}"),
        }
    }
}

impl std::error::Error for JitError {}

impl From<String> for JitError {
    fn from(e: String) -> Self {
        JitError::Codegen(e)
    }
}

impl JitProgram {
    /// Compiles every function body of `program` (language version `version`, 2 to 5).
    pub fn compile(program: &Rc<Program>, version: u32) -> Result<JitProgram, JitError> {
        if version < 2 {
            return Err(JitError::Version1);
        }
        let mut c = codegen::Compiler::new()?;
        c.legacy = version < 4;
        c.pre5 = version < 5;
        let mut layouts = Vec::with_capacity(program.funcs.len());
        let mut coverage = Coverage::default();
        for fi in 0..program.funcs.len() {
            let facts = analysis::analyze(program, fi);
            let layout = c.compile(program, fi, &facts)?;
            coverage.add(&layout.coverage);
            layouts.push(layout);
        }
        c.module.finalize_definitions().map_err(codegen::err)?;
        let funcs: Vec<Option<CompiledFn>> = layouts
            .into_iter()
            .enumerate()
            .map(|(fi, l)| {
                Some(CompiledFn {
                    entry: c.module.get_finalized_function(l.id),
                    layout: BodyLayout::new(
                        &program.funcs[fi],
                        l.temps,
                        l.iters,
                        &l.params,
                        &l.dyn_slots,
                        l.frame_slots,
                    ),
                    _caches: l.caches,
                })
            })
            .collect();
        let compiled = funcs.iter().filter(|f| f.is_some()).count();
        Ok(JitProgram {
            funcs,
            coverage,
            compiled,
            module: Some(c.module),
            program: program.clone(),
        })
    }

    /// The program the code was generated from.
    pub fn program(&self) -> &Rc<Program> {
        &self.program
    }

    /// How the IR nodes of the program are executed.
    pub fn coverage(&self) -> Coverage {
        self.coverage
    }

    /// Number of function bodies compiled (out of `program().funcs.len()`).
    pub fn compiled_functions(&self) -> usize {
        self.compiled
    }
}

impl Drop for JitProgram {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if let Some(module) = self.module.take() {
            // SAFETY: the entry points into the module's memory are only reachable through
            // `self.funcs`, used by `run` while `self` is borrowed; nothing of it can be
            // running or be called once `self` is being dropped.
            unsafe { module.free_memory() };
        }
    }
}

impl Backend for JitProgram {
    fn layout(&self, func: FuncIdx) -> Option<&BodyLayout> {
        match self.funcs.get(func) {
            Some(Some(f)) => Some(&f.layout),
            _ => None,
        }
    }

    #[allow(unsafe_code)]
    fn run(&self, func: FuncIdx, body: &mut Body<'_, '_, '_>) -> Result<Exit, RuntimeError> {
        let Some(Some(f)) = self.funcs.get(func) else {
            return Err(body.take_error());
        };
        let (counter, limit) = body.ops().raw_parts();
        let ctx = NativeCtx::of(body);
        let p = std::ptr::from_mut(body).cast::<u8>();
        // SAFETY: `f.entry` is a function this program's module generated with the `Entry`
        // signature (`codegen::Compiler`), and the module is alive (owned by `self`). Its
        // arguments are valid for the whole call: `p` is the exclusive body borrowed for the
        // call (handed back to the helpers only), `counter` and `limit` point into the
        // shared cells of the AI's operation counter, which outlive the run and are only
        // accessed through `Cell` operations meanwhile; `ctx` is on this stack frame and
        // points to the body's temporaries (reserved by the interpreter for `f.layout`, not
        // reallocated while the body runs), its frame's `this` and the AI's globals (never
        // resized), all alive for the call. The code reads and writes them in place only
        // where no Rust reference to them is live (between helper calls), with the layout
        // `native::layout` measured.
        let code = unsafe {
            let entry = std::mem::transmute::<*const u8, Entry>(f.entry);
            entry(p, counter, limit, &raw const ctx)
        };
        match code {
            0 => Ok(Exit::End),
            3 => Ok(Exit::Return),
            _ => Err(body.take_error()),
        }
    }
}

/// The JIT backend of a compiled program (`None` when it did not compile or is a version 1
/// program, which the interpreter runs).
pub fn backend(compiled: &Compiled) -> Option<Rc<dyn Backend>> {
    let program = compiled.program.as_ref()?;
    let jit = JitProgram::compile(program, compiled.version.number()).ok()?;
    Some(Rc::new(jit))
}

/// Compiles and runs a program like [`leekscript_vm::run`], with the JIT.
pub fn run(source: &str, options: &RunOptions) -> RunOutcome {
    run_hosted(source, options, None, &mut NoHost)
}

/// [`run`] with host functions and constants, like [`leekscript_vm::run_hosted`].
pub fn run_hosted(
    source: &str,
    options: &RunOptions,
    manifest: Option<&HostManifest>,
    host: &mut dyn HostFunctions,
) -> RunOutcome {
    leekscript_vm::run_hosted_with(source, options, manifest, host, &backend)
}
