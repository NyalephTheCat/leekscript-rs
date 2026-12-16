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
//! their charge sites, operations spec §2) → a tree-walking interpreter over
//! the runtime crate (values, operators, library, dynamic charges).
//!
//! ```
//! use leekscript_vm::{run, RunOptions};
//!
//! let out = run("var a = [1, 2] return a + [3]", &RunOptions::default());
//! assert_eq!(out.result.as_deref(), Some("[1, 2, 3]"));
//! ```
//!
//! # Hosts and persistent AIs
//!
//! A host describes its functions and constants in a [`HostManifest`] (crate
//! `leekscript-host`). [`compile`] resolves host names against it (arity, argument types and
//! version availability with the library's diagnostics); the lowering charges a host call's
//! fixed cost at the call site and the interpreter dispatches it by id to the host's
//! [`HostFunctions`] implementation, which receives a [`HostVm`] handle on the running AI.
//!
//! An [`Ai`] is one persistent instance of a compiled program: its static initialisation runs
//! once, then [`Ai::run_turn`] runs the main block with a fresh operation budget while globals
//! persist between turns.
//!
//! ```
//! use leekscript_host::{FnId, HostFunction, HostManifest, HostType};
//! use leekscript_runtime::{RuntimeError, Value};
//! use leekscript_vm::{Ai, AiOptions, CompileOptions, HostFunctions, HostVm, compile};
//!
//! struct Counter(i64);
//! impl HostFunctions for Counter {
//!     fn call(&mut self, _: FnId, _: &[Value], _: &mut dyn HostVm) -> Result<Value, RuntimeError> {
//!         self.0 += 1;
//!         Ok(Value::Int(self.0))
//!     }
//! }
//!
//! let mut manifest = HostManifest::new("doc", "1");
//! manifest.functions.push(HostFunction::new(FnId(1), "tick", HostType::Int).cost(3));
//! let compiled = compile(
//!     "global calls = 0 calls += tick() return calls",
//!     &CompileOptions::new().manifest(&manifest),
//! );
//! let mut ai = Ai::new(&compiled, &AiOptions::default()).unwrap();
//! let mut host = Counter(0);
//! assert!(matches!(ai.run_turn(&mut host, 1_000).result, Value::Int(1)));
//! assert!(matches!(ai.run_turn(&mut host, 1_000).result, Value::Int(3)));
//! ```

use std::collections::HashMap;
use std::rc::Rc;

use leekscript_analysis::{Analysis, FileArg};
use leekscript_host::{HostManifest, ManifestHash};
use leekscript_runtime::{Clock, Ctx, Host, LogEntry, RuntimeError, Value, Version as RtVersion};
use leekscript_syntax::{
    Diagnostic, IncludeResolver, LineCol, ParseOptions, Parsed, SourceMap, Version,
    parse_with_includes,
};

mod host;
mod interp;
pub mod ir;
mod lower;
pub mod profile;

pub use host::{HostFunctions, HostVm, NoHost, arg, array, array_v4, int_arg, map, string};
pub use interp::backend::{
    BODY_RET_OFFSET, Backend, Body, BodyLayout, Exit, MemberCache, NO_TEMP, Operand, Step,
    TAG_BOOL, TAG_INT, TAG_NULL, TAG_REAL, TAG_REF,
};

use interp::{Vm, VmState};

/// Name of a program compiled from a single snippet (what `getSourceFile()` returns).
pub const SNIPPET_NAME: &str = lower::SOURCE_FILE;

/// Options of [`compile`].
#[derive(Debug, Clone, Copy)]
pub struct CompileOptions<'a> {
    /// Language version (a `// @version` pragma of the root file may override it).
    pub version: Version,
    /// Strict mode (a `// @strict` pragma of the root file may turn it on).
    pub strict: bool,
    /// Host functions and constants.
    pub manifest: Option<&'a HostManifest>,
    /// Name of the root file (`getSourceFile()`, include resolution, diagnostics).
    pub name: &'a str,
}

impl Default for CompileOptions<'_> {
    fn default() -> Self {
        CompileOptions {
            version: Version::V4,
            strict: false,
            manifest: None,
            name: SNIPPET_NAME,
        }
    }
}

impl<'a> CompileOptions<'a> {
    /// Version 4, not strict, no host, named [`SNIPPET_NAME`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the version.
    pub fn version(mut self, version: Version) -> Self {
        self.version = version;
        self
    }

    /// Sets strict mode.
    pub fn strict(mut self, strict: bool) -> Self {
        self.strict = strict;
        self
    }

    /// Sets the host manifest.
    pub fn manifest(mut self, manifest: &'a HostManifest) -> Self {
        self.manifest = Some(manifest);
        self
    }

    /// Sets the root file name.
    pub fn name(mut self, name: &'a str) -> Self {
        self.name = name;
        self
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

    /// Whether the run logged a system error (one a call caught, the run going on).
    pub fn logged_error(&self) -> bool {
        self.logs
            .iter()
            .any(|l| matches!(l, LogEntry::System { error: true, .. }))
    }
}

/// A compiled program: analysis, lowered IR and the source files.
pub struct Compiled {
    /// Diagnostics (parse then analysis), spans indexing [`SourceMap::text`] of
    /// [`Compiled::sources`].
    pub diagnostics: Vec<Diagnostic>,
    /// Effective version.
    pub version: Version,
    /// Effective strict mode.
    pub strict: bool,
    /// The analysis.
    pub analysis: Analysis,
    /// The lowered program (`None` when compilation failed).
    pub program: Option<Rc<ir::Program>>,
    /// The source files (root first).
    pub sources: SourceMap,
    /// Hash of the manifest the program was compiled against.
    pub manifest_hash: Option<ManifestHash>,
}

impl Compiled {
    /// Whether compilation succeeded.
    pub fn is_ok(&self) -> bool {
        self.program.is_some()
    }

    /// File name and position (1-based line, 0-based UTF-16 column) of a diagnostic.
    pub fn locate(&self, d: &Diagnostic) -> (&str, LineCol) {
        let loc = self.sources.locate_span(d.span);
        (self.sources.files()[loc.file].name.as_str(), loc.pos)
    }
}

/// Parses, analyses and lowers a single source file: a lone source has no folder, so every
/// `include` is `AI_NOT_EXISTING` (see [`compile_with_includes`]).
pub fn compile(source: &str, options: &CompileOptions<'_>) -> Compiled {
    // A lone source has no folder: every file it includes is missing (`AI_NOT_EXISTING`).
    compile_with_includes(source, options, &mut |_: &str, _: &str| None)
}

/// Parses, analyses and lowers a program made of the root file `source` (named
/// `options.name`) and the files it includes, loaded through `resolver` (syntax spec §7.9).
/// Diagnostics of included files point into their own file ([`Compiled::locate`]).
pub fn compile_with_includes(
    source: &str,
    options: &CompileOptions<'_>,
    resolver: &mut dyn IncludeResolver,
) -> Compiled {
    let p = parse_with_includes(
        options.name,
        source,
        &ParseOptions {
            version: options.version,
            strict: options.strict,
            allow_unreleased: true,
            lsx: false,
        },
        resolver,
    );
    finish(p.parsed, p.sources, options, resolver)
}

/// Resolves the literal file paths of `fileRead` and of host functions with a file argument
/// like includes, relative to the calling file, within the reference's limits: 64 K characters
/// a file and 256 K in all, a file counted once whatever path names it.
struct LiteralFiles<'r> {
    resolver: &'r mut dyn IncludeResolver,
    kept: HashMap<String, Rc<str>>,
    total: usize,
}

impl LiteralFiles<'_> {
    fn resolve(&mut self, sources: &SourceMap, at: u32, path: &str) -> Option<FileArg> {
        let loc = sources.locate(at as usize);
        let from = sources.files()[loc.file].name.clone();
        let (name, text) = self.resolver.resolve(&from, path)?;
        if let Some(t) = self.kept.get(&name) {
            return Some(FileArg::Found(t.clone()));
        }
        // Java `String.length`: UTF-16 units.
        let n = text.encode_utf16().count();
        if n > leekscript_runtime::ctx::FILE_MAX_SIZE
            || self.total + n > leekscript_runtime::ctx::FILES_MAX_TOTAL
        {
            return Some(FileArg::TooLarge);
        }
        self.total += n;
        let t: Rc<str> = Rc::from(text);
        self.kept.insert(name, t.clone());
        Some(FileArg::Found(t))
    }
}

fn finish(
    parsed: Parsed,
    sources: SourceMap,
    options: &CompileOptions<'_>,
    resolver: &mut dyn IncludeResolver,
) -> Compiled {
    let mut diagnostics = parsed.diagnostics.clone();
    let fatal_parse = parsed.diagnostics.iter().any(Diagnostic::is_error);
    let index = options.manifest.map(HostManifest::index);
    let mut literal_files = LiteralFiles {
        resolver,
        kept: HashMap::new(),
        total: 0,
    };
    let mut files = |at: u32, path: &str| literal_files.resolve(&sources, at, path);
    let analysis = leekscript_analysis::analyze_with_files(
        &parsed,
        sources.text(),
        index.as_ref(),
        &mut files,
    );
    diagnostics.extend(analysis.diagnostics.iter().cloned());
    let ok = !fatal_parse && !analysis.has_error();
    let program = ok.then(|| {
        Rc::new(
            lower::Lowerer::new(
                &analysis,
                &sources,
                parsed.version.number(),
                parsed.strict,
                index.as_ref(),
            )
            .lower(&parsed.program),
        )
    });
    Compiled {
        diagnostics,
        version: parsed.version,
        strict: parsed.strict,
        analysis,
        program,
        sources,
        manifest_hash: options.manifest.map(HostManifest::hash),
    }
}

/// Options of an [`Ai`].
#[derive(Debug, Clone, Copy)]
pub struct AiOptions {
    /// Seed of the AI's random generator.
    pub seed: i64,
    /// RAM limit in 8-byte units (accounting persists across turns).
    pub max_ram: i64,
    /// Maximum LeekScript call depth before `STACKOVERFLOW`.
    pub max_depth: usize,
    /// The AI's clock (`getDate`, `getTime`…).
    pub clock: Clock,
}

impl Default for AiOptions {
    fn default() -> Self {
        AiOptions {
            seed: 0,
            max_ram: leekscript_runtime::budget::DEFAULT_RAM_LIMIT,
            max_depth: 6000,
            clock: Clock::default(),
        }
    }
}

/// The outcome of a turn ([`Ai::run_turn`]) or of a call into the AI ([`Ai::call`]).
#[derive(Debug, Clone, Default)]
pub struct TurnOutcome {
    /// The returned value (`null` after an error).
    pub result: Value,
    /// The operation counter at the end (the overflowing value after `TOO_MUCH_OPERATIONS`).
    pub ops: i64,
    /// RAM used at the end, in units.
    pub ram: i64,
    /// The fatal error that ended the run, if any (the AI stays usable).
    pub error: Option<RuntimeError>,
    /// Log entries emitted during the run (debug output, logged errors), in order.
    pub logs: Vec<LogEntry>,
    /// With [`TurnOutcome::error`]: the LeekScript trace where it was raised
    /// (`\t▶ AI <file>, line <n>\n` per frame, innermost first).
    pub trace: Option<String>,
}

/// Returned by [`Ai::new`] for a program that did not compile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotCompiled;

impl std::fmt::Display for NotCompiled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the program did not compile")
    }
}

impl std::error::Error for NotCompiled {}

/// A persistent instance of a compiled program (one entity's AI in a fight).
///
/// Lifecycle (semantics spec §1, operations spec §1.4): the static initialisation (class
/// values, static fields) runs once — explicitly with [`Ai::init`] or implicitly at the start
/// of the first run, after the counter reset, so that it is charged to that run; then each
/// [`Ai::run_turn`] resets the operation counter, sets the turn's budget and runs the main
/// block. Globals, static fields and function-value identities persist; top-level `var`s are
/// locals of each turn. A fatal error (budget exceeded, run-time error, host error) ends the
/// run only.
///
/// Dropping an `Ai` releases everything its program allocated, reference cycles included
/// (containers holding each other, closures capturing themselves, static fields holding
/// instances of their class; operations spec §5.4): its static fields and its closures'
/// captures are emptied, its variables dropped, then the containers only cycles keep alive are
/// freed ([`leekscript_runtime::Ram::collect_cycles`]). A container the host kept (a returned
/// array…) stays as it is, with what it reaches; a closure the host kept no longer holds its
/// captures (it cannot run without its AI anyway).
pub struct Ai {
    program: Rc<ir::Program>,
    /// A compiling backend running function bodies in place of the interpreter.
    backend: Option<Rc<dyn Backend>>,
    state: VmState,
    manifest_hash: Option<ManifestHash>,
    /// Declared last: dropped after the state.
    _release: ReleaseCycles,
}

/// Frees the containers of an AI that only reference cycles keep alive, when dropped after
/// the rest of the AI.
struct ReleaseCycles(leekscript_runtime::Ram);

impl Drop for ReleaseCycles {
    fn drop(&mut self) {
        self.0.collect_cycles();
    }
}

impl std::fmt::Debug for Ai {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ai")
            .field("version", &self.state.ctx.version)
            .field("ops", &self.state.ctx.ops.operations())
            .finish_non_exhaustive()
    }
}

impl Ai {
    /// Instantiates a compiled program.
    pub fn new(compiled: &Compiled, options: &AiOptions) -> Result<Ai, NotCompiled> {
        let program = compiled.program.clone().ok_or(NotCompiled)?;
        Ok(Ai::from_program(
            program,
            compiled.version,
            compiled.strict,
            compiled.manifest_hash,
            options,
        ))
    }

    /// Instantiates a lowered program directly (without its [`Compiled`] analysis and
    /// sources: a program loaded from a compiled plugin), compiled for language `version` in
    /// `strict` mode against the manifest of hash `manifest_hash`.
    pub fn from_program(
        program: Rc<ir::Program>,
        version: Version,
        strict: bool,
        manifest_hash: Option<ManifestHash>,
        options: &AiOptions,
    ) -> Ai {
        let mut ctx = Ctx::new(RtVersion(version.number() as u8));
        ctx.strict = strict;
        ctx.ram.set_limit(options.max_ram);
        ctx.rng.set_seed(options.seed);
        ctx.clock = options.clock;
        let release = ReleaseCycles(ctx.ram.clone());
        let state = VmState::new(&program, ctx, options.max_depth);
        Ai {
            program,
            backend: None,
            state,
            manifest_hash,
            _release: release,
        }
    }

    /// Hash of the manifest the program was compiled against.
    pub fn manifest_hash(&self) -> Option<ManifestHash> {
        self.manifest_hash
    }

    /// The lowered program this AI runs.
    pub fn program(&self) -> &Rc<ir::Program> {
        &self.program
    }

    /// Runs the function bodies `backend` compiled with it instead of interpreting them
    /// (`backend` must have been built from [`Ai::program`]); `None` interprets everything.
    pub fn set_backend(&mut self, backend: Option<Rc<dyn Backend>>) {
        self.backend = backend;
    }

    /// Turns operation profiling on or off. While it is on, every run ([`Ai::run_turn`],
    /// [`Ai::run_main`], [`Ai::call`], [`Ai::init`]) is interpreted (the backend is not used)
    /// and its operations are attributed to the functions and source lines that spent them
    /// ([`profile`]); [`Ai::take_profile`] collects them. Results, operations and logs are the
    /// same as without profiling. Turning it off drops the profile taken so far.
    pub fn set_profiling(&mut self, on: bool) {
        match (on, self.state.prof.is_some()) {
            (true, false) => {
                self.state.prof = Some(Box::new(profile::Profiler::new(&self.program)));
            }
            (false, true) => self.state.prof = None,
            _ => {}
        }
    }

    /// Whether operation profiling is on ([`Ai::set_profiling`]).
    pub fn is_profiling(&self) -> bool {
        self.state.prof.is_some()
    }

    /// The profile of the runs since profiling was turned on or since the last call; its
    /// counters restart from zero. `None` when profiling is off.
    pub fn take_profile(&mut self) -> Option<profile::Profile> {
        let program = &self.program;
        self.state.prof.as_deref_mut().map(|p| p.take(program))
    }

    /// Profiling: a run starts.
    fn profile_begin(&mut self) {
        let now = self.state.ctx.ops.operations();
        if let Some(p) = self.state.prof.as_deref_mut() {
            p.begin(now);
        }
    }

    /// Profiling: the run ends.
    fn profile_end(&mut self) {
        let now = self.state.ctx.ops.operations();
        if let Some(p) = self.state.prof.as_deref_mut() {
            p.end(now);
        }
    }

    /// The runtime context (operation counter and limit, RAM, random generator, log, clock).
    pub fn ctx(&self) -> &Ctx {
        &self.state.ctx
    }

    /// Mutable runtime context: hosts use it to adjust the counter between runs (hooks,
    /// summons, plant awakenings — operations spec §1.5–1.6) or to charge the fight layer's
    /// unchecked error-log costs.
    pub fn ctx_mut(&mut self) -> &mut Ctx {
        &mut self.state.ctx
    }

    /// Whether the static initialisation has run.
    pub fn is_initialised(&self) -> bool {
        self.state.initialised
    }

    /// Runs the static initialisation if it has not run yet, charging the current counter
    /// (no reset). It runs at most once, even when it fails.
    pub fn init(&mut self, host: &mut dyn HostFunctions) -> Result<(), RuntimeError> {
        if self.state.initialised {
            return Ok(());
        }
        self.profile_begin();
        let r = self.init_inner(host);
        self.profile_end();
        r
    }

    /// [`Ai::init`] within a run (profiled as part of it).
    fn init_inner(&mut self, host: &mut dyn HostFunctions) -> Result<(), RuntimeError> {
        if self.state.initialised {
            return Ok(());
        }
        self.state.initialised = true;
        self.state.reset_calls();
        let r = Vm::new(
            &self.program,
            self.backend.as_deref(),
            &mut self.state,
            Some(host),
        )
        .init_classes();
        self.state.reset_calls();
        self.log_warning(r)
    }

    /// Logs the console warning line an error carries (`[RAM error] RAM used: N`…), as the
    /// reference does just before raising it.
    fn log_warning<T>(&mut self, r: Result<T, RuntimeError>) -> Result<T, RuntimeError> {
        if let Err(RuntimeError {
            warning: Some(w), ..
        }) = &r
        {
            self.state.ctx.log.push(LogEntry::Console {
                level: leekscript_runtime::LogLevel::Warning,
                text: w.clone(),
                color: None,
            });
        }
        r
    }

    /// Runs one turn: resets the operation counter, sets the limit to `budget`, runs the
    /// static initialisation if needed, then the main block.
    pub fn run_turn(&mut self, host: &mut dyn HostFunctions, budget: i64) -> TurnOutcome {
        self.state.ctx.ops.reset();
        self.state.ctx.ops.set_limit(budget);
        self.run_main(host)
    }

    /// Runs the main block with the counter and limit as they are (no reset), after the
    /// static initialisation if needed.
    pub fn run_main(&mut self, host: &mut dyn HostFunctions) -> TurnOutcome {
        self.profile_begin();
        let r = self.init_inner(host).and_then(|()| {
            self.state.reset_calls();
            let r = Vm::new(
                &self.program,
                self.backend.as_deref(),
                &mut self.state,
                Some(host),
            )
            .run_main();
            self.log_warning(r)
        });
        self.profile_end();
        self.outcome(r)
    }

    /// Calls a function value of this AI (a hook such as `beforeFight`, a callback stored by
    /// the host) with the counter and limit as they are, after the static initialisation if
    /// needed.
    pub fn call(&mut self, host: &mut dyn HostFunctions, f: &Value, args: &[Value]) -> TurnOutcome {
        self.profile_begin();
        let r = self.init_inner(host).and_then(|()| {
            self.state.reset_calls();
            let r = HostVm::call(
                &mut Vm::new(
                    &self.program,
                    self.backend.as_deref(),
                    &mut self.state,
                    None,
                ),
                host,
                f,
                args,
            );
            self.log_warning(r)
        });
        self.profile_end();
        self.outcome(r)
    }

    /// The declared parameter count of a function value (a host calling a closure with
    /// `null` for each declared parameter, like summon AIs, uses it).
    pub fn param_count(&mut self, f: &Value) -> Option<usize> {
        let mut host = NoHost;
        Host::param_count(
            &mut Vm::new(
                &self.program,
                self.backend.as_deref(),
                &mut self.state,
                Some(&mut host),
            ),
            f,
        )
    }

    /// The value of the named user function `name` (`None` if the program declares none).
    pub fn function(&mut self, name: &str) -> Option<Value> {
        let i = self
            .program
            .funcs
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, f)| f.kind == ir::FuncKind::Named && f.name == name)?
            .0;
        if let Some(v) = self.state.named(i) {
            return Some(v.clone());
        }
        let mut host = NoHost;
        Some(
            Vm::new(
                &self.program,
                self.backend.as_deref(),
                &mut self.state,
                Some(&mut host),
            )
            .named_value(i),
        )
    }

    /// Runs `f` with the AI as a runtime-library [`Host`] (rendering, conversions, building
    /// values outside a turn), `host` serving the host functions it may reach.
    pub fn with_runtime<T>(
        &mut self,
        host: &mut dyn HostFunctions,
        f: impl FnOnce(&mut dyn Host) -> T,
    ) -> T {
        let mut vm = Vm::new(
            &self.program,
            self.backend.as_deref(),
            &mut self.state,
            Some(host),
        );
        f(&mut vm)
    }

    fn outcome(&mut self, r: Result<Value, RuntimeError>) -> TurnOutcome {
        self.state.reset_calls();
        let trace = self.state.error_trace.take();
        let (result, error) = match r {
            Ok(v) => (v, None),
            Err(e) => (Value::Null, Some(e)),
        };
        TurnOutcome {
            result,
            ops: self.state.ctx.ops.operations(),
            ram: self.state.ctx.ram.used(),
            trace: error.as_ref().map(|_| trace.unwrap_or_default()),
            error,
            logs: std::mem::take(&mut self.state.ctx.log.entries),
        }
    }
}

/// Compiles and runs a program (the official test harness sequence: compile, static
/// initialisation, counter reset, run, export of the result).
pub fn run(source: &str, options: &RunOptions) -> RunOutcome {
    run_hosted(source, options, None, &mut NoHost)
}

/// [`run`] with host functions and constants.
pub fn run_hosted(
    source: &str,
    options: &RunOptions,
    manifest: Option<&HostManifest>,
    host: &mut dyn HostFunctions,
) -> RunOutcome {
    run_hosted_with(source, options, manifest, host, &|_| None)
}

/// [`run_hosted`] with the AI's function bodies run by the backend `backend` builds from
/// the compiled program (`None`: interpreted).
pub fn run_hosted_with(
    source: &str,
    options: &RunOptions,
    manifest: Option<&HostManifest>,
    host: &mut dyn HostFunctions,
    backend: &dyn Fn(&Compiled) -> Option<Rc<dyn Backend>>,
) -> RunOutcome {
    let compiled = compile(
        source,
        &CompileOptions {
            version: options.version,
            strict: options.strict,
            manifest,
            name: SNIPPET_NAME,
        },
    );
    let ai = Ai::new(&compiled, &options.ai_options());
    let Ok(mut ai) = ai else {
        return RunOutcome {
            diagnostics: compiled.diagnostics,
            ..RunOutcome::default()
        };
    };
    ai.set_backend(backend(&compiled));
    let mut out = run_ai(ai, options, host);
    out.diagnostics = compiled.diagnostics;
    out
}

impl RunOptions {
    /// The options of the [`Ai`] a [`run`] instantiates.
    pub fn ai_options(&self) -> AiOptions {
        AiOptions {
            seed: self.seed,
            max_ram: self.max_ram,
            max_depth: self.max_depth,
            clock: Clock::default(),
        }
    }
}

/// Runs an AI instance like [`run`] runs a compiled program (static initialisation, counter
/// reset, run with `options.max_ops`, export of the result); `ai` must have been created with
/// [`RunOptions::ai_options`]. The outcome has no diagnostics.
pub fn run_ai(mut ai: Ai, options: &RunOptions, host: &mut dyn HostFunctions) -> RunOutcome {
    let mut out = RunOutcome::default();
    let mut logs = Vec::new();
    ai.ctx_mut().ops.set_limit(i64::MAX / 2);
    if let Err(e) = ai.init(host) {
        out.ops = ai.ctx().ops.operations();
        out.ram = ai.ctx().ram.used();
        out.error = Some(e);
        out.logs = std::mem::take(&mut ai.ctx_mut().log.entries);
        return out;
    }
    let turn = ai.run_turn(host, options.max_ops);
    out.ops = turn.ops;
    logs.extend(turn.logs);
    match turn.error {
        None => {
            ai.ctx_mut().ops.set_limit(i64::MAX / 2);
            match ai.with_runtime(host, |h| {
                leekscript_runtime::render::export(h, &turn.result)
            }) {
                Ok(s) => out.result = Some(s.to_string_lossy()),
                Err(e) => out.error = Some(e),
            }
        }
        Some(e) => out.error = Some(e),
    }
    out.ram = ai.ctx().ram.used();
    logs.extend(std::mem::take(&mut ai.ctx_mut().log.entries));
    out.logs = logs;
    out
}
