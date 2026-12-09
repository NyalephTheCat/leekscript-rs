//! A JSON request/response API over the LeekScript toolchain (unofficial): what the language
//! bindings (`leekscript-capi`, `leekscript-py`, `leekscript-wasm`) expose, so that they stay
//! thin and produce exactly the same output.
//!
//! Every operation takes a typed request (unknown fields are rejected, missing fields take
//! their defaults) and returns a typed response, both `serde` types:
//!
//! | operation | request | response | over |
//! |---|---|---|---|
//! | [`parse`] | [`ParseRequest`] | [`CheckResponse`] | `leekscript_syntax::parse_with_includes` |
//! | [`check`] | [`CheckRequest`] | [`CheckResponse`] | `leekscript_vm::compile_with_includes` |
//! | [`format()`] | [`FormatRequest`] | [`FormatResponse`] | `leekscript_fmt::format` |
//! | [`run`] | [`RunRequest`] | [`RunResponse`] | `leekscript_vm::run_hosted` |
//! | [`AiSession`] | [`AiRequest`] | [`CheckResponse`], [`TurnResponse`] | `leekscript_vm::Ai` |
//!
//! The `*_json` functions take and return JSON text.
//!
//! ```
//! let out = leekscript_json::run_json(r#"{"source": "return 1 + 2"}"#).unwrap();
//! let out: serde_json::Value = serde_json::from_str(&out).unwrap();
//! assert_eq!(out["result"], "3");
//! ```

use std::collections::BTreeMap;

use leekscript_host::HostManifest;
use leekscript_runtime::{LogEntry, LogLevel, RuntimeError};
use leekscript_syntax::{Diagnostic, ParseOptions, SourceMap, Version, resolve_relative};
use leekscript_vm::{
    Ai, AiOptions, CompileOptions, Compiled, NoHost, RunOptions, SNIPPET_NAME,
    compile_with_includes,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

// -- errors -----------------------------------------------------------------------------------

/// What kind of failure an [`ApiError`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// The request is malformed (bad JSON, unknown field, version out of range, invalid
    /// manifest).
    BadRequest,
    /// The operation could not be done (formatting a file with syntax errors).
    Failed,
}

/// An error of the API (not a LeekScript diagnostic or run-time error, which are part of the
/// responses).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    /// Kind of failure.
    pub kind: ErrorKind,
    /// Human-readable message.
    pub message: String,
}

impl ApiError {
    /// A [`ErrorKind::BadRequest`] error.
    pub fn bad_request(message: impl Into<String>) -> Self {
        ApiError {
            kind: ErrorKind::BadRequest,
            message: message.into(),
        }
    }

    /// A [`ErrorKind::Failed`] error.
    pub fn failed(message: impl Into<String>) -> Self {
        ApiError {
            kind: ErrorKind::Failed,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self.kind {
            ErrorKind::BadRequest => "bad request",
            ErrorKind::Failed => "failed",
        };
        write!(f, "{kind}: {}", self.message)
    }
}

impl std::error::Error for ApiError {}

// -- requests ---------------------------------------------------------------------------------

fn default_version() -> u32 {
    4
}

fn default_name() -> String {
    SNIPPET_NAME.to_owned()
}

/// A program: a root file and the files it may include.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ParseRequest {
    /// Text of the root file.
    pub source: String,
    /// Name of the root file (default `/<snippet>`, what a lone snippet is called).
    pub name: String,
    /// Other files by name, for `include` (resolved relative to the including file).
    pub files: BTreeMap<String, String>,
    /// Language version, 1 to 5 (a `// @version` pragma may override it). Default 4.
    pub version: u32,
    /// Strict mode (a `// @strict` pragma may turn it on).
    pub strict: bool,
}

impl Default for ParseRequest {
    fn default() -> Self {
        ParseRequest {
            source: String::new(),
            name: default_name(),
            files: BTreeMap::new(),
            version: default_version(),
            strict: false,
        }
    }
}

/// A program to analyse against an optional host manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CheckRequest {
    /// Text of the root file.
    pub source: String,
    /// Name of the root file (default `/<snippet>`).
    pub name: String,
    /// Other files by name, for `include`.
    pub files: BTreeMap<String, String>,
    /// Language version, 1 to 5. Default 4.
    pub version: u32,
    /// Strict mode.
    pub strict: bool,
    /// Host functions and constants (`leekscript-host` manifest JSON).
    pub manifest: Option<HostManifest>,
}

impl Default for CheckRequest {
    fn default() -> Self {
        CheckRequest {
            source: String::new(),
            name: default_name(),
            files: BTreeMap::new(),
            version: default_version(),
            strict: false,
            manifest: None,
        }
    }
}

/// A file to format.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FormatRequest {
    /// The file's text.
    pub source: String,
    /// Language version of a file without a `// @version` pragma. Default 4.
    pub version: u32,
    /// Formatter options, as in `leekscript.toml` (`indent-style`, `indent-width`,
    /// `max-width`, `brace-style`).
    pub config: leekscript_fmt::Config,
}

impl Default for FormatRequest {
    fn default() -> Self {
        FormatRequest {
            source: String::new(),
            version: default_version(),
            config: leekscript_fmt::Config::default(),
        }
    }
}

/// A snippet to compile and run once (`leekscript_vm::run`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RunRequest {
    /// The program.
    pub source: String,
    /// Language version, 1 to 5. Default 4.
    pub version: u32,
    /// Strict mode.
    pub strict: bool,
    /// Operation budget (default: unlimited, as in the official tests).
    pub max_ops: i64,
    /// RAM budget in 8-byte units.
    pub max_ram: i64,
    /// Maximum call depth before `STACKOVERFLOW`.
    pub max_depth: usize,
    /// Seed of the random generator.
    pub seed: i64,
    /// Host constants and function signatures. There is no host behind the functions: calling
    /// one is a run-time error.
    pub manifest: Option<HostManifest>,
}

impl Default for RunRequest {
    fn default() -> Self {
        let o = RunOptions::default();
        RunRequest {
            source: String::new(),
            version: default_version(),
            strict: o.strict,
            max_ops: o.max_ops,
            max_ram: o.max_ram,
            max_depth: o.max_depth,
            seed: o.seed,
            manifest: None,
        }
    }
}

/// A persistent AI: a program compiled once, whose globals persist between turns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AiRequest {
    /// Text of the root file.
    pub source: String,
    /// Name of the root file (default `/<snippet>`).
    pub name: String,
    /// Other files by name, for `include`.
    pub files: BTreeMap<String, String>,
    /// Language version, 1 to 5. Default 4.
    pub version: u32,
    /// Strict mode.
    pub strict: bool,
    /// Host constants and function signatures (no host behind the functions).
    pub manifest: Option<HostManifest>,
    /// Seed of the random generator.
    pub seed: i64,
    /// RAM limit in 8-byte units (accounting persists across turns).
    pub max_ram: i64,
    /// Maximum call depth before `STACKOVERFLOW`.
    pub max_depth: usize,
}

impl Default for AiRequest {
    fn default() -> Self {
        let o = AiOptions::default();
        AiRequest {
            source: String::new(),
            name: default_name(),
            files: BTreeMap::new(),
            version: default_version(),
            strict: false,
            manifest: None,
            seed: o.seed,
            max_ram: o.max_ram,
            max_depth: o.max_depth,
        }
    }
}

// -- responses --------------------------------------------------------------------------------

/// Severity of a diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Blocks compilation.
    Error,
    /// Does not block compilation.
    Warning,
}

/// A parse or analysis diagnostic with its position.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticJson {
    /// Official error code name (`UNKNOWN_VARIABLE_OR_FUNCTION`, …).
    pub code: String,
    /// Error or warning.
    pub severity: Severity,
    /// Message parameters, in the reference's order.
    pub params: Vec<String>,
    /// File the diagnostic points into.
    pub file: String,
    /// 1-based line of the start.
    pub line: u32,
    /// 0-based column of the start, in UTF-16 code units.
    pub column: u32,
    /// 1-based line of the end.
    pub end_line: u32,
    /// 0-based column of the end, in UTF-16 code units.
    pub end_column: u32,
    /// Byte offset of the start in the file.
    pub start: usize,
    /// Byte offset of the end in the file.
    pub end: usize,
}

/// Diagnostics of a program ([`parse`], [`check`], [`AiSession::new`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResponse {
    /// No error-level diagnostic.
    pub ok: bool,
    /// Effective language version (after pragmas).
    pub version: u32,
    /// Effective strict mode.
    pub strict: bool,
    /// Files of the program, root first, then in loading order.
    pub files: Vec<String>,
    /// Diagnostics in emission order.
    pub diagnostics: Vec<DiagnosticJson>,
}

/// A formatted file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatResponse {
    /// The formatted text.
    pub formatted: String,
    /// Whether formatting changed the text.
    pub changed: bool,
}

/// A fatal run-time error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeErrorJson {
    /// Official error code name.
    pub code: String,
    /// Rendered parameters.
    pub params: Vec<String>,
    /// Console warning logged before the error (`[RAM error] …`), if any.
    pub warning: Option<String>,
}

/// One entry of the AI log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LogJson {
    /// A console line (`debug`, `debugW`, `debugE`, `debugC`, library output).
    Console {
        /// `standard`, `warning` or `error`.
        level: String,
        /// The text.
        text: String,
        /// Explicit colour (`debugC`).
        color: Option<i32>,
    },
    /// A logged system error or warning.
    System {
        /// Error (`true`) or warning.
        error: bool,
        /// Official error code name.
        code: String,
        /// Parameters.
        params: Vec<String>,
        /// Stack trace.
        trace: String,
    },
}

/// The outcome of [`run`] (`leekscript_vm::RunOutcome`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunResponse {
    /// The result rendered as the official tests print it, when the program compiled and ran
    /// without a fatal error.
    pub result: Option<String>,
    /// Operations counted.
    pub ops: i64,
    /// RAM used at the end, in units.
    pub ram: i64,
    /// The fatal run-time error, if any.
    pub error: Option<RuntimeErrorJson>,
    /// Parse and analysis diagnostics.
    pub diagnostics: Vec<DiagnosticJson>,
    /// The AI log.
    pub logs: Vec<LogJson>,
}

/// The outcome of one turn of an [`AiSession`] (`leekscript_vm::TurnOutcome`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnResponse {
    /// The returned value rendered as the official tests print it (`None` after an error).
    pub result: Option<String>,
    /// Operations of the turn (the overflowing value after `TOO_MUCH_OPERATIONS`).
    pub ops: i64,
    /// RAM used at the end, in units.
    pub ram: i64,
    /// The fatal error that ended the turn, if any (the AI stays usable).
    pub error: Option<RuntimeErrorJson>,
    /// Log entries of the turn.
    pub logs: Vec<LogJson>,
    /// With an error: the LeekScript stack trace.
    pub trace: Option<String>,
}

// -- conversions ------------------------------------------------------------------------------

fn version(n: u32) -> Result<Version, ApiError> {
    Version::from_number(n)
        .ok_or_else(|| ApiError::bad_request(format!("version {n} is not between 1 and 5")))
}

fn manifest(m: &Option<HostManifest>) -> Result<Option<&HostManifest>, ApiError> {
    match m {
        Some(m) => {
            m.validate()
                .map_err(|e| ApiError::bad_request(format!("invalid manifest: {e}")))?;
            Ok(Some(m))
        }
        None => Ok(None),
    }
}

/// A diagnostic located in its program's files.
pub fn diagnostic_json(sources: &SourceMap, d: &Diagnostic) -> DiagnosticJson {
    let start = sources.locate(d.span.start as usize);
    let end = sources.locate(d.span.end as usize);
    let file = &sources.files()[start.file];
    let local = |offset: u32| (offset as usize).clamp(file.start, file.end) - file.start;
    DiagnosticJson {
        code: d.code.name().to_owned(),
        severity: if d.is_error() {
            Severity::Error
        } else {
            Severity::Warning
        },
        params: d.params.clone(),
        file: file.name.clone(),
        line: start.pos.line,
        column: start.pos.column,
        end_line: end.pos.line,
        end_column: end.pos.column,
        start: local(d.span.start),
        end: local(d.span.end),
    }
}

fn diagnostics(sources: &SourceMap, list: &[Diagnostic]) -> Vec<DiagnosticJson> {
    list.iter().map(|d| diagnostic_json(sources, d)).collect()
}

/// A run-time error.
pub fn runtime_error_json(e: &RuntimeError) -> RuntimeErrorJson {
    RuntimeErrorJson {
        code: e.code.name().to_owned(),
        params: e.params.clone(),
        warning: e.warning.clone(),
    }
}

/// A log entry.
pub fn log_json(entry: &LogEntry) -> LogJson {
    match entry {
        LogEntry::Console { level, text, color } => LogJson::Console {
            level: match level {
                LogLevel::Standard => "standard",
                LogLevel::Warning => "warning",
                LogLevel::Error => "error",
            }
            .to_owned(),
            text: text.clone(),
            color: *color,
        },
        LogEntry::System {
            error,
            code,
            params,
            trace,
        } => LogJson::System {
            error: *error,
            code: code.name().to_owned(),
            params: params.clone(),
            trace: trace.clone(),
        },
    }
}

fn resolver(
    files: &BTreeMap<String, String>,
) -> impl FnMut(&str, &str) -> Option<(String, String)> {
    |from: &str, path: &str| {
        let name = resolve_relative(from, path);
        files.get(&name).map(|t| (name, t.clone()))
    }
}

fn file_names(sources: &SourceMap) -> Vec<String> {
    sources.files().iter().map(|f| f.name.clone()).collect()
}

fn compiled_response(compiled: &Compiled) -> CheckResponse {
    CheckResponse {
        ok: compiled.is_ok(),
        version: compiled.version.number(),
        strict: compiled.strict,
        files: file_names(&compiled.sources),
        diagnostics: diagnostics(&compiled.sources, &compiled.diagnostics),
    }
}

// -- operations -------------------------------------------------------------------------------

/// Parses a program (syntax diagnostics only, includes resolved among `files`).
pub fn parse(request: &ParseRequest) -> Result<CheckResponse, ApiError> {
    let options = ParseOptions {
        version: version(request.version)?,
        strict: request.strict,
        ..ParseOptions::default()
    };
    let p = leekscript_syntax::parse_with_includes(
        &request.name,
        &request.source,
        &options,
        &mut resolver(&request.files),
    );
    Ok(CheckResponse {
        ok: p.parsed.is_ok(),
        version: p.parsed.version.number(),
        strict: p.parsed.strict,
        files: file_names(&p.sources),
        diagnostics: diagnostics(&p.sources, &p.parsed.diagnostics),
    })
}

fn compile(
    source: &str,
    name: &str,
    files: &BTreeMap<String, String>,
    v: u32,
    strict: bool,
    m: &Option<HostManifest>,
) -> Result<Compiled, ApiError> {
    let options = CompileOptions {
        version: version(v)?,
        strict,
        manifest: manifest(m)?,
        name,
    };
    Ok(compile_with_includes(
        source,
        &options,
        &mut resolver(files),
    ))
}

/// Parses and analyses a program (every diagnostic, includes resolved among `files`, host
/// names against `manifest`).
pub fn check(request: &CheckRequest) -> Result<CheckResponse, ApiError> {
    let compiled = compile(
        &request.source,
        &request.name,
        &request.files,
        request.version,
        request.strict,
        &request.manifest,
    )?;
    Ok(compiled_response(&compiled))
}

/// Formats a file. A file with syntax errors is an [`ErrorKind::Failed`] error.
pub fn format(request: &FormatRequest) -> Result<FormatResponse, ApiError> {
    let config = leekscript_fmt::Config {
        version: version(request.version)?,
        ..request.config.clone()
    };
    let formatted = leekscript_fmt::format(&request.source, &config)
        .map_err(|e| ApiError::failed(e.to_string()))?;
    Ok(FormatResponse {
        changed: formatted != request.source,
        formatted,
    })
}

/// Compiles and runs a snippet once, as the official tests do (`leekscript_vm::run_hosted`
/// without host functions).
pub fn run(request: &RunRequest) -> Result<RunResponse, ApiError> {
    let options = RunOptions {
        version: version(request.version)?,
        strict: request.strict,
        max_ops: request.max_ops,
        max_ram: request.max_ram,
        max_depth: request.max_depth,
        seed: request.seed,
    };
    let out = leekscript_vm::run_hosted(
        &request.source,
        &options,
        manifest(&request.manifest)?,
        &mut NoHost,
    );
    let sources = SourceMap::single(SNIPPET_NAME, &request.source);
    Ok(RunResponse {
        result: out.result,
        ops: out.ops,
        ram: out.ram,
        error: out.error.as_ref().map(runtime_error_json),
        diagnostics: diagnostics(&sources, &out.diagnostics),
        logs: out.logs.iter().map(log_json).collect(),
    })
}

/// A persistent AI instance (`leekscript_vm::Ai`) without host functions: its static
/// initialisation runs once, then each [`AiSession::run_turn`] runs the main block with a
/// fresh operation budget while globals persist.
#[derive(Debug)]
pub struct AiSession {
    ai: Ai,
}

impl AiSession {
    /// Compiles the program. Returns its diagnostics, and the session when it compiled.
    pub fn new(request: &AiRequest) -> Result<(Option<AiSession>, CheckResponse), ApiError> {
        let compiled = compile(
            &request.source,
            &request.name,
            &request.files,
            request.version,
            request.strict,
            &request.manifest,
        )?;
        let response = compiled_response(&compiled);
        let options = AiOptions {
            seed: request.seed,
            max_ram: request.max_ram,
            max_depth: request.max_depth,
            ..AiOptions::default()
        };
        let session = Ai::new(&compiled, &options).ok().map(|ai| AiSession { ai });
        Ok((session, response))
    }

    /// Runs one turn with an operation budget.
    pub fn run_turn(&mut self, budget: i64) -> TurnResponse {
        let turn = self.ai.run_turn(&mut NoHost, budget);
        let mut logs: Vec<LogJson> = turn.logs.iter().map(log_json).collect();
        let mut error = turn.error.as_ref().map(runtime_error_json);
        let mut result = None;
        if turn.error.is_none() {
            // Rendering is not part of the turn's budget (as in `run_hosted_with`).
            self.ai.ctx_mut().ops.set_limit(i64::MAX / 2);
            match self.ai.with_runtime(&mut NoHost, |h| {
                leekscript_runtime::render::export(h, &turn.result)
            }) {
                Ok(s) => result = Some(s.to_string_lossy()),
                Err(e) => error = Some(runtime_error_json(&e)),
            }
            logs.extend(
                self.ai
                    .ctx_mut()
                    .log
                    .entries
                    .drain(..)
                    .map(|e| log_json(&e)),
            );
        }
        TurnResponse {
            result,
            ops: turn.ops,
            ram: self.ai.ctx().ram.used(),
            error,
            logs,
            trace: turn.trace,
        }
    }
}

// -- JSON text --------------------------------------------------------------------------------

/// Parses a request from JSON text.
pub fn request<T: DeserializeOwned>(json: &str) -> Result<T, ApiError> {
    serde_json::from_str(json).map_err(|e| ApiError::bad_request(e.to_string()))
}

/// Serialises a response to JSON text.
pub fn response<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("responses always serialise")
}

/// [`parse`] on JSON text.
pub fn parse_json(json: &str) -> Result<String, ApiError> {
    parse(&request(json)?).map(|r| response(&r))
}

/// [`check`] on JSON text.
pub fn check_json(json: &str) -> Result<String, ApiError> {
    check(&request(json)?).map(|r| response(&r))
}

/// [`format()`] on JSON text.
pub fn format_json(json: &str) -> Result<String, ApiError> {
    format(&request(json)?).map(|r| response(&r))
}

/// [`run`] on JSON text.
pub fn run_json(json: &str) -> Result<String, ApiError> {
    run(&request(json)?).map(|r| response(&r))
}

/// [`AiSession::new`] on JSON text: the session (when the program compiled) and the
/// [`CheckResponse`] as JSON.
pub fn ai_new_json(json: &str) -> Result<(Option<AiSession>, String), ApiError> {
    AiSession::new(&request(json)?).map(|(s, r)| (s, response(&r)))
}

/// The toolchain version (this crate's).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
