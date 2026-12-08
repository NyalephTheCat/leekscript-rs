//! LeekScript lowering and reference interpreter (unofficial, clean-room), for language
//! versions 1 to 5.
//!
//! Versions 1–3 (`docs/spec/legacy.md`) are selected at lowering time: legacy array
//! literals, loose `==`, v1 division and `^=`, and the v1 cell model expressed as explicit
//! IR operations — [`ir::Expr::Copy`] / [`ir::Expr::CopyResult`] where a value read from a
//! cell is stored into another cell, [`ir::Expr::CellReturn`] / [`ir::Expr::PassReturn`]
//! for functions returning a cell, [`ir::Expr::RefArg`] for arguments passed with their
//! cell (aliased by `@` parameters) and [`ir::Expr::Alias`]. Version 4/5 programs never
//! contain these nodes.
//!
//! Pipeline: [`leekscript_syntax::parse`] → [`leekscript_analysis::analyze`] → lowering to
//! [`ir::Program`] (resolved slots, typed conversions, static operation charges attached to
//! their charge sites, operations spec §2) → [`interp::Vm`], a tree-walking interpreter over
//! the runtime crate (values, operators, library, dynamic charges).
//!
//! ```
//! use leekscript_vm::{run, RunOptions};
//!
//! let out = run("var a = [1, 2] return a + [3]", &RunOptions::default());
//! assert_eq!(out.result.as_deref(), Some("[1, 2, 3]"));
//! ```
//!
//! Host (fight) functions are supplied as [`External`] entries: the analysis resolves their
//! names, the lowering charges their fixed cost at the call site and the interpreter calls
//! their implementation with the evaluated arguments.

use std::rc::Rc;

use leekscript_analysis::Analysis;
use leekscript_runtime::{Ctx, Host, LogEntry, RuntimeError, Value, Version as RtVersion};
use leekscript_syntax::{Diagnostic, ParseOptions, Version, parse};

pub mod interp;
pub mod ir;
mod lower;

pub use interp::Vm;

/// Implementation of a host function.
pub type ExternalFn = Rc<dyn Fn(&mut dyn Host, &[Value]) -> Result<Value, RuntimeError>>;

/// A host (fight) function callable by name from LeekScript.
#[derive(Clone)]
pub struct External {
    /// Name.
    pub name: String,
    /// Minimum argument count.
    pub min_args: usize,
    /// Maximum argument count.
    pub max_args: usize,
    /// Fixed (static) operation cost, charged at the call site like a library function.
    pub cost: i64,
    /// Implementation (dynamic charges are its own business).
    pub imp: ExternalFn,
}

impl std::fmt::Debug for External {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "External({})", self.name)
    }
}

/// Options of [`run`].
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// Language version (a `// @version` pragma may override it).
    pub version: Version,
    /// Strict mode (a `// @strict` pragma may turn it on).
    pub strict: bool,
    /// Operation budget (`cores × 1 000 000` in fights; default: unlimited as in the official
    /// tests).
    pub max_ops: i64,
    /// RAM budget in 8-byte units.
    pub max_ram: i64,
    /// Maximum LeekScript call depth before `STACKOVERFLOW`.
    pub max_depth: usize,
    /// Seed of the AI's random generator.
    pub seed: i64,
    /// Host functions.
    pub externals: Vec<External>,
}

impl Default for RunOptions {
    fn default() -> Self {
        RunOptions {
            version: Version::V4,
            strict: false,
            max_ops: i64::MAX / 2,
            max_ram: leekscript_runtime::budget::DEFAULT_RAM_LIMIT,
            max_depth: 6000,
            seed: 0,
            externals: Vec::new(),
        }
    }
}

/// The outcome of [`run`].
#[derive(Debug, Clone, Default)]
pub struct RunOutcome {
    /// The program's result, rendered as the official tests print it (`export`), when it
    /// compiled and ran without a fatal error.
    pub result: Option<String>,
    /// Parse and analysis diagnostics, in emission order.
    pub diagnostics: Vec<Diagnostic>,
    /// Operations counted (0 when the program did not compile).
    pub ops: i64,
    /// RAM used at the end, in units.
    pub ram: i64,
    /// The fatal run-time error, if any.
    pub error: Option<RuntimeError>,
    /// The AI log (debug output, logged errors).
    pub logs: Vec<LogEntry>,
}

impl RunOutcome {
    /// The first ERROR-level diagnostic (compilation failure).
    pub fn compile_error(&self) -> Option<&Diagnostic> {
        self.diagnostics.iter().find(|d| d.is_error())
    }

    /// The first warning.
    pub fn first_warning(&self) -> Option<&Diagnostic> {
        self.diagnostics.iter().find(|d| !d.is_error())
    }
}

/// A compiled program: syntax tree, analysis and lowered IR.
pub struct Compiled {
    /// Diagnostics (parse then analysis).
    pub diagnostics: Vec<Diagnostic>,
    /// Effective version.
    pub version: Version,
    /// Effective strict mode.
    pub strict: bool,
    /// The analysis.
    pub analysis: Analysis,
    /// The lowered program (`None` when compilation failed).
    pub program: Option<ir::Program>,
}

/// Parses, analyses and lowers a source file.
pub fn compile(source: &str, version: Version, strict: bool, externals: &[External]) -> Compiled {
    let parsed = parse(
        source,
        &ParseOptions {
            version,
            strict,
            allow_unreleased: true,
        },
    );
    let mut diagnostics = parsed.diagnostics.clone();
    let fatal_parse = parsed.diagnostics.iter().any(Diagnostic::is_error);
    let names: Vec<(String, usize, usize)> = externals
        .iter()
        .map(|e| (e.name.clone(), e.min_args, e.max_args))
        .collect();
    let lookup = move |n: &str| names.iter().find(|x| x.0 == n).map(|x| (x.1, x.2));
    let analysis = leekscript_analysis::analyze_with(&parsed, source, &lookup);
    diagnostics.extend(analysis.diagnostics.iter().cloned());
    let ok = !fatal_parse && !analysis.has_error();
    let program = ok.then(|| {
        lower::Lowerer::new(
            &analysis,
            source,
            parsed.version.number(),
            parsed.strict,
            externals,
        )
        .lower(&parsed.program)
    });
    Compiled {
        diagnostics,
        version: parsed.version,
        strict: parsed.strict,
        analysis,
        program,
    }
}

/// Compiles and runs a program (the official test harness sequence: compile, static
/// initialisation, counter reset, run, export of the result).
pub fn run(source: &str, options: &RunOptions) -> RunOutcome {
    let compiled = compile(source, options.version, options.strict, &options.externals);
    let mut out = RunOutcome {
        diagnostics: compiled.diagnostics,
        ..RunOutcome::default()
    };
    let Some(program) = compiled.program else {
        return out;
    };
    let mut ctx = Ctx::new(RtVersion(compiled.version.number() as u8));
    ctx.strict = compiled.strict;
    ctx.ops.set_limit(i64::MAX / 2);
    ctx.ram.set_limit(options.max_ram);
    ctx.rng.set_seed(options.seed);
    let mut vm = Vm::new(&program, ctx, &options.externals, options.max_depth);
    let r = vm.init_classes().and_then(|()| {
        vm.ctx.ops.reset();
        vm.ctx.ops.set_limit(options.max_ops);
        vm.run_main()
    });
    match r {
        Ok(v) => {
            out.ops = vm.ctx.ops.operations();
            vm.ctx.ops.set_limit(i64::MAX / 2);
            match leekscript_runtime::render::export(&mut vm, &v) {
                Ok(s) => out.result = Some(s.to_string_lossy()),
                Err(e) => out.error = Some(e),
            }
        }
        Err(e) => {
            out.ops = vm.ctx.ops.operations();
            out.error = Some(e);
        }
    }
    out.ram = vm.ctx.ram.used();
    out.logs = std::mem::take(&mut vm.ctx.log.entries);
    out
}
