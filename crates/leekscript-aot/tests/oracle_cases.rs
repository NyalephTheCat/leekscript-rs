//! Replays cases recorded from the Java oracle (`cargo xtask oracle run`) on every backend —
//! the interpreter, the JIT and compiled plugins — and checks each run against the oracle's
//! answer: the outcome (result, or run-time error and its parameters), the operation count,
//! the log (system entries with their parameters, console lines) and the diagnostic codes.
//!
//! Data: `tests/data/*.jsonl`, one case per line,
//! `{"id", "code", "version", "strict", "oracle": {<the oracle's response>}}`.
//! `ORACLE_CASES=<file>` replays another file of the same format instead (reported, not
//! asserted).
//!
//! * `casts.jsonl`: `a = g(v)` with `g` returning its argument untyped, for every declared
//!   type (and strict-mode `var` typed by its initialiser) × value kind, v4, strict and not.
//! * `casts-static.jsonl`: `null` reaching container slots (variables, parameters through
//!   every kind of call, returns, fields, `as`) from values statically of the slot's type
//!   or not, v3–5, strict and not.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use leekscript_aot::{BuildOptions, Plugin, PluginProgram, build};
use leekscript_jit::JitProgram;
use leekscript_runtime::{LogEntry, LogLevel};
use leekscript_syntax::Version;
use leekscript_vm::{
    Backend, CompileOptions, Compiled, NoHost, RunOptions, RunOutcome, compile, run, run_ai,
    run_hosted_with,
};
use serde_json::{Value, json};

/// Operation budget of a case without `max_ops`.
const MAX_OPS: i64 = 20_000_000;

/// One recorded case.
struct Case {
    id: String,
    code: String,
    options: RunOptions,
    oracle: Value,
}

fn load(path: &Path) -> Vec<Case> {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let v: Value = serde_json::from_str(l).expect("valid case");
            let version = match v["version"].as_u64() {
                Some(1) => Version::V1,
                Some(2) => Version::V2,
                Some(3) => Version::V3,
                Some(4) => Version::V4,
                _ => Version::V5,
            };
            Case {
                id: v["id"].to_string(),
                code: v["code"].as_str().unwrap_or_default().to_owned(),
                options: RunOptions {
                    version,
                    strict: v["strict"].as_bool().unwrap_or(false),
                    seed: v["seed"].as_i64().unwrap_or(0),
                    // Bounded: the oracle stops a run looping forever with `TIMEOUT`.
                    max_ops: v["max_ops"].as_i64().unwrap_or(MAX_OPS),
                    ..RunOptions::default()
                },
                oracle: v["oracle"].clone(),
            }
        })
        .collect()
}

/// What is compared, ours and the oracle's in the same shape.
fn observed(out: &RunOutcome) -> Value {
    let outcome = if let Some(e) = out.compile_error() {
        json!(["C", e.code.name()])
    } else if let Some(e) = &out.error {
        json!(["E", e.code.name(), e.params])
    } else {
        json!(["R", out.result])
    };
    let logs: Vec<Value> = out
        .logs
        .iter()
        .map(|l| match l {
            LogEntry::Console { level, text, .. } => {
                let t = match level {
                    LogLevel::Standard => 1,
                    LogLevel::Warning => 2,
                    LogLevel::Error => 3,
                };
                json!([t, text])
            }
            LogEntry::System {
                error,
                code,
                params,
                ..
            } => json!([if *error { 8 } else { 7 }, code.name(), params]),
        })
        .collect();
    let mut diags: Vec<String> = out
        .diagnostics
        .iter()
        .map(|d| d.code.name().to_owned())
        .collect();
    diags.sort();
    let ops = if out.compile_error().is_some() {
        Value::Null
    } else {
        json!(out.ops)
    };
    json!({"outcome": outcome, "ops": ops, "logs": logs, "diagnostics": diags})
}

fn expected(o: &Value) -> Value {
    let outcome = if o["ops"].is_null() {
        json!(["C", o["errors"][0]["code"]])
    } else if let Some(e) = o["exception"].as_str() {
        json!([
            "E",
            e,
            o["exception_params"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        ])
    } else {
        json!(["R", o["result"]])
    };
    let mut names = o["logged_errors"].as_array().into_iter().flatten();
    let logs: Vec<Value> = o["logs"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|l| {
            let t = l[1].as_i64().unwrap_or(0);
            if t >= 6 && l[3].is_number() {
                json!([t, names.next(), l[4]])
            } else {
                json!([t, l[2]])
            }
        })
        .collect();
    let mut diags: Vec<String> = ["errors", "warnings"]
        .iter()
        .flat_map(|k| o[*k].as_array().into_iter().flatten())
        .filter_map(|d| d["code"].as_str().map(str::to_owned))
        .collect();
    diags.sort();
    json!({"outcome": outcome, "ops": o["ops"], "logs": logs, "diagnostics": diags})
}

/// The cases' runs through compiled plugins (one library), in order.
fn run_plugins(cases: &[Case], dir: &Path, tag: &str) -> Vec<RunOutcome> {
    let compiled: Vec<Compiled> = cases
        .iter()
        .map(|c| {
            compile(
                &c.code,
                &CompileOptions::new()
                    .version(c.options.version)
                    .strict(c.options.strict),
            )
        })
        .collect();
    let ok: Vec<usize> = (0..cases.len()).filter(|&i| compiled[i].is_ok()).collect();
    let names: Vec<String> = ok.iter().map(|i| format!("case{i}")).collect();
    let programs: Vec<PluginProgram<'_>> = ok
        .iter()
        .zip(&names)
        .map(|(&i, n)| PluginProgram::from_compiled(n, &compiled[i]).expect("program"))
        .collect();
    let path = dir.join(format!("{tag}.{}", leekscript_aot::LIBRARY_EXTENSION));
    build(&programs, &path, &BuildOptions::default()).expect("build");
    let plugin = Plugin::open(&path, None).expect("load");
    let mut outcomes: Vec<RunOutcome> = compiled
        .iter()
        .map(|c| RunOutcome {
            diagnostics: c.diagnostics.clone(),
            ..RunOutcome::default()
        })
        .collect();
    for (&i, p) in ok.iter().zip(plugin.programs()) {
        let options = &cases[i].options;
        let mut out = run_ai(p.ai(&options.ai_options()), options, &mut NoHost);
        out.diagnostics = compiled[i].diagnostics.clone();
        outcomes[i] = out;
    }
    drop(plugin);
    let _ = std::fs::remove_file(&path);
    outcomes
}

/// Replays a file on the three backends: the disagreements per backend.
fn replay(path: &Path) -> BTreeMap<&'static str, Vec<String>> {
    let cases = load(path);
    let tag = path.file_stem().and_then(|s| s.to_str()).unwrap_or("cases");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("oracle-cases");
    std::fs::create_dir_all(&dir).expect("directory");
    let jit = |c: &Compiled| -> Option<Rc<dyn Backend>> {
        let program = c.program.as_ref()?;
        Some(Rc::new(
            JitProgram::compile(program, c.version.number()).ok()?,
        ))
    };
    let plugins = run_plugins(&cases, &dir, tag);
    let mut failures: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    for (case, plugin) in cases.iter().zip(&plugins) {
        let want = expected(&case.oracle);
        let runs = [
            ("interpreter", run(&case.code, &case.options)),
            (
                "jit",
                run_hosted_with(&case.code, &case.options, None, &mut NoHost, &jit),
            ),
            ("plugin", plugin.clone()),
        ];
        for (backend, out) in runs {
            let got = observed(&out);
            let list = failures.entry(backend).or_default();
            if got != want {
                list.push(format!(
                    "{} v{}{}: {}\n  ours:   {got}\n  oracle: {want}",
                    case.id,
                    case.options.version.number(),
                    if case.options.strict { " strict" } else { "" },
                    case.code
                ));
            }
        }
    }
    println!("{}: {} cases", path.display(), cases.len());
    for (backend, list) in &failures {
        println!("  {backend}: {} agree", cases.len() - list.len());
    }
    failures
}

#[test]
fn backends_match_oracle_recordings() {
    if let Ok(file) = std::env::var("ORACLE_CASES") {
        for (backend, list) in replay(Path::new(&file)) {
            for f in list {
                println!("[{backend}] {f}");
            }
        }
        return;
    }
    let data = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&data)
        .expect("tests/data")
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .collect();
    files.sort();
    let mut all = Vec::new();
    for file in files {
        for (backend, list) in replay(&file) {
            all.extend(list.into_iter().map(|f| format!("[{backend}] {f}")));
        }
    }
    for f in &all {
        println!("{f}");
    }
    assert!(
        all.is_empty(),
        "{} disagreements with the oracle",
        all.len()
    );
}
