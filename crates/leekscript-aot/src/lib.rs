//! Ahead-of-time compilation of LeekScript AIs to native **plugins** (shared libraries) and
//! their loader (unofficial, clean-room), with the reference interpreter's exact results,
//! errors, operation counts, RAM accounting and logs.
//!
//! A plugin holds one or more compiled programs. [`build`] compiles them with the JIT's code
//! generator ([`leekscript_jit::aot`]) into an object file and links it into a shared
//! library; [`Plugin::open`] checks a plugin file and loads it, each program then running
//! as an [`Ai`](leekscript_vm::Ai) whose [`Backend`](leekscript_vm::Backend) is the plugin's
//! code — the same interface as the JIT backend.
//!
//! What a plugin contains ([`abi`], `docs/plugins.md`):
//!
//! * a fixed header: magic, ABI version, toolchain version, helper-table size and
//!   fingerprint, payload size and checksum;
//! * a payload: target triple and CPU features of the code, then per program its name,
//!   language version, strict flag, the hash of the host manifest it was compiled against,
//!   its lowered IR ([`codec`]: the interpreter still runs calls, the constructs not
//!   compiled and the helpers' operations), its body layouts and its table references;
//! * the compiled bodies, exported C functions.
//!
//! The plugin links nothing — no Rust runtime, no C library: compiled code reaches the
//! runtime helpers of the loading process through a `#[repr(C)]` table of function pointers
//! passed to every body, followed by the addresses of the IR nodes of the program decoded
//! at load time and of inline caches.
//!
//! ```no_run
//! use leekscript_aot::{BuildOptions, Plugin, PluginProgram, build};
//! use leekscript_vm::{AiOptions, CompileOptions, NoHost, compile};
//!
//! let compiled = compile("var s = 0 for (var i = 0; i < 10; i++) { s += i } return s",
//!     &CompileOptions::new());
//! let program = PluginProgram::from_compiled("main", &compiled).unwrap();
//! build(&[program], "ai.so".as_ref(), &BuildOptions::default()).unwrap();
//!
//! let plugin = Plugin::open("ai.so".as_ref(), None).unwrap();
//! let mut ai = plugin.program().unwrap().ai(&AiOptions::default());
//! let turn = ai.run_turn(&mut NoHost, 1_000_000);
//! assert!(matches!(turn.result, leekscript_runtime::Value::Int(45)));
//! ```

pub mod abi;
mod build;
pub mod codec;
mod error;
mod load;

pub use build::{BuildOptions, BuildReport, PluginProgram, build, link, object};
pub use error::AotError;
pub use load::{LoadedProgram, Plugin, ProgramInfo};

/// The shared-library file extension of the host (`so`, `dylib`, `dll`).
pub const LIBRARY_EXTENSION: &str = std::env::consts::DLL_EXTENSION;
