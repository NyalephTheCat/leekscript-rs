//! Differential conformance through compiled plugins: every case of `conformance/cases.json`
//! (skipped when missing) is compiled for each version it applies to (v1 … v5), the programs
//! are compiled into plugins (many per library), loaded back, and run from the decoded
//! program with the plugin's code; the outcomes must be identical to the interpreter's —
//! result, fatal error, diagnostics, operation count, RAM and log — and the pass rates must
//! match the interpreter's minimums. Every program also survives an encode / decode / encode
//! round trip of its IR unchanged.
//!
//! `CONFORMANCE_FILTER=<substring>` restricts the run to matching case ids.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use leekscript_aot::{BuildOptions, Plugin, PluginProgram, build, codec};
use leekscript_syntax::Version;
use leekscript_vm::{
    CompileOptions, Compiled, NoHost, RunOptions, RunOutcome, compile, run, run_ai,
};
use serde_json::Value;

/// Minimum pass rates (percent) per version, as asserted for the interpreter.
const MIN_RATES: [(u32, f64); 5] = [(1, 99.95), (2, 100.0), (3, 100.0), (4, 100.0), (5, 100.0)];

/// Programs per plugin library.
const BATCH: usize = 400;

/// Everything observable of a run.
fn fingerprint(out: &RunOutcome) -> String {
    format!(
        "result={:?}\nerror={:?}\nops={}\nram={}\nlogs={:?}\ndiags={:?}",
        out.result,
        out.error,
        out.ops,
        out.ram,
        out.logs,
        out.diagnostics
            .iter()
            .map(|d| (d.code.name(), d.params.clone(), d.span))
            .collect::<Vec<_>>()
    )
}

/// The official harness's verdict (a reduced copy of the interpreter conformance check).
fn passes(out: &RunOutcome, expect: &Value) -> bool {
    let compile = out.compile_error().map(|d| d.code.name());
    let exception = out.error.as_ref().map(|e| e.code.name());
    if let Some(expected) = expect.get("equals").and_then(Value::as_str) {
        let got = if let Some(e) = out.compile_error() {
            Some(format!("{} [{}]", e.code.name(), e.params.join(", ")))
        } else if let Some(e) = &out.error {
            Some(e.code.name().to_string())
        } else {
            out.result.clone()
        };
        return got.as_deref() == Some(expected);
    }
    if let Some(kind) = expect.get("error").and_then(Value::as_str) {
        if kind == "NONE" {
            return compile.is_none() && exception.is_none();
        }
        return exception == Some(kind) || compile == Some(kind);
    }
    if let Some(kind) = expect.get("warning").and_then(Value::as_str) {
        return compile.is_none() && out.first_warning().is_some_and(|w| w.code.name() == kind);
    }
    if let Some(n) = expect.get("ops").and_then(Value::as_i64) {
        return (if compile.is_some() { 0 } else { out.ops }) == n;
    }
    if let Some(a) = expect.get("almost").and_then(Value::as_array) {
        let value = a.first().and_then(Value::as_f64).unwrap_or(0.0);
        let delta = a.get(1).and_then(Value::as_f64).unwrap_or(1e-10);
        let got = out.result.as_deref().and_then(|r| r.parse::<f64>().ok());
        return got.is_some_and(|r| (r - value).abs() < delta);
    }
    false
}

/// One case run for one version.
struct Item<'c> {
    id: &'c str,
    code: &'c str,
    expect: &'c Value,
    options: RunOptions,
    compiled: Compiled,
}

/// Runs `items` through plugins of [`BATCH`] programs; returns the outcomes in order.
fn run_plugins(items: &[Item<'_>], dir: &Path, tag: &str) -> Vec<RunOutcome> {
    let mut outcomes: Vec<Option<RunOutcome>> = items.iter().map(|_| None).collect();
    // Programs that did not compile: the outcome is the diagnostics (no plugin).
    let ok: Vec<usize> = (0..items.len())
        .filter(|&i| {
            if items[i].compiled.is_ok() {
                return true;
            }
            outcomes[i] = Some(RunOutcome {
                diagnostics: items[i].compiled.diagnostics.clone(),
                ..RunOutcome::default()
            });
            false
        })
        .collect();
    for (k, chunk) in ok.chunks(BATCH).enumerate() {
        let names: Vec<String> = chunk.iter().map(|&i| items[i].id.to_owned()).collect();
        let programs: Vec<PluginProgram<'_>> = chunk
            .iter()
            .zip(&names)
            .map(|(&i, n)| PluginProgram::from_compiled(n, &items[i].compiled).expect("program"))
            .collect();
        for p in &programs {
            let bytes = codec::encode(p.program).expect("encode");
            let again = codec::encode(&codec::decode(&bytes).expect("decode")).expect("encode");
            assert!(bytes == again, "{}: IR round trip differs", p.name);
        }
        let path = dir.join(format!("{tag}-{k}.{}", leekscript_aot::LIBRARY_EXTENSION));
        build(&programs, &path, &BuildOptions::default()).expect("build");
        let plugin = Plugin::open(&path, None).expect("load");
        for (&i, p) in chunk.iter().zip(plugin.programs()) {
            let item = &items[i];
            let mut out = run_ai(p.ai(&item.options.ai_options()), &item.options, &mut NoHost);
            out.diagnostics = item.compiled.diagnostics.clone();
            outcomes[i] = Some(out);
        }
        drop(plugin);
        let _ = std::fs::remove_file(&path);
    }
    outcomes
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect()
}

#[test]
fn plugins_match_interpreter_on_conformance() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let Ok(text) = std::fs::read_to_string(root.join("conformance/cases.json")) else {
        eprintln!("differential: conformance/cases.json not found, skipping");
        return;
    };
    let cases: Vec<Value> = serde_json::from_str(&text).expect("valid cases.json");
    let filter = std::env::var("CONFORMANCE_FILTER").ok();
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("aot-differential");
    std::fs::create_dir_all(&dir).expect("directory");
    let mut mismatches = Vec::new();
    let mut tally: BTreeMap<u32, (usize, usize, usize)> = BTreeMap::new();
    for version in [
        Version::V1,
        Version::V2,
        Version::V3,
        Version::V4,
        Version::V5,
    ] {
        let n = version.number();
        let mut items = Vec::new();
        for case in &cases {
            let id = case["id"].as_str().unwrap_or("?");
            if let Some(f) = &filter
                && !id.contains(f.as_str())
            {
                continue;
            }
            let min = case["min_version"].as_u64().unwrap_or(1) as u32;
            let max = case["max_version"].as_u64().unwrap_or(5) as u32;
            if n < min || n > max {
                continue;
            }
            let code = case["code"].as_str().unwrap_or("");
            let options = RunOptions {
                version,
                strict: case["strict"].as_bool().unwrap_or(false),
                max_ops: 200_000_000,
                ..RunOptions::default()
            };
            let compiled = compile(
                code,
                &CompileOptions::new()
                    .version(version)
                    .strict(options.strict),
            );
            items.push(Item {
                id,
                code,
                expect: &case["expect"],
                options,
                compiled,
            });
        }
        let outcomes = run_plugins(&items, &dir, &format!("v{n}"));
        for (item, plugin) in items.iter().zip(&outcomes) {
            let interp = run(item.code, &item.options);
            let t = tally.entry(n).or_default();
            t.0 += 1;
            t.1 += usize::from(passes(plugin, item.expect));
            if fingerprint(&interp) == fingerprint(plugin) {
                t.2 += 1;
            } else if mismatches.len() < 40 {
                mismatches.push(format!(
                    "{} v{n}: {}\n--- interpreter\n{}\n--- plugin\n{}\n",
                    item.id,
                    item.code,
                    fingerprint(&interp),
                    fingerprint(plugin)
                ));
            }
        }
    }
    for (v, (runs, pass, same)) in &tally {
        println!("v{v}: {runs} runs, plugin pass {pass}, identical to interpreter {same}");
    }
    for m in &mismatches {
        println!("{m}");
    }
    assert!(
        mismatches.is_empty(),
        "plugins diverge from the interpreter"
    );
    if filter.is_none() {
        for (v, min) in MIN_RATES {
            let (runs, pass, _) = tally.get(&v).copied().unwrap_or_default();
            let rate = 100.0 * pass as f64 / runs.max(1) as f64;
            assert!(rate >= min, "v{v}: plugin pass rate {rate:.2}% < {min}%");
        }
    }
}
