//! Differential conformance: every case of `conformance/cases.json` (skipped when missing) runs
//! through the interpreter and through the JIT for each version it applies to (v1 … v5); the
//! outcomes must be identical — result, fatal error, diagnostics, operation count, RAM and log
//! — and the JIT's pass rates against the expectations must match the interpreter's minimums.
//!
//! `CONFORMANCE_FILTER=<substring>` restricts the run to matching case ids.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;

use leekscript_jit::{Coverage, JitProgram};
use leekscript_syntax::Version;
use leekscript_vm::{Backend, Compiled, NoHost, RunOptions, RunOutcome, run, run_hosted_with};
use serde_json::Value;

/// Minimum pass rates (percent) per version, as asserted for the interpreter.
const MIN_RATES: [(u32, f64); 5] = [(1, 99.95), (2, 100.0), (3, 100.0), (4, 100.0), (5, 100.0)];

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

#[test]
fn jit_matches_interpreter_on_conformance() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let Ok(text) = std::fs::read_to_string(root.join("conformance/cases.json")) else {
        eprintln!("differential: conformance/cases.json not found, skipping");
        return;
    };
    let cases: Vec<Value> = serde_json::from_str(&text).expect("valid cases.json");
    let filter = std::env::var("CONFORMANCE_FILTER").ok();
    let coverage = RefCell::new(Coverage::default());
    let functions = RefCell::new((0usize, 0usize));
    let make = |c: &Compiled| -> Option<Rc<dyn Backend>> {
        let program = c.program.as_ref()?;
        let jit = JitProgram::compile(program, c.version.number()).ok()?;
        coverage.borrow_mut().add_assign(&jit.coverage());
        let mut f = functions.borrow_mut();
        f.0 += program.funcs.len();
        f.1 += jit.compiled_functions();
        Some(Rc::new(jit))
    };
    let mut mismatches = Vec::new();
    let mut tally: BTreeMap<u32, (usize, usize, usize)> = BTreeMap::new();
    for case in &cases {
        let id = case["id"].as_str().unwrap_or("?");
        if let Some(f) = &filter
            && !id.contains(f.as_str())
        {
            continue;
        }
        for version in [
            Version::V1,
            Version::V2,
            Version::V3,
            Version::V4,
            Version::V5,
        ] {
            let n = version.number();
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
            let interp = run(code, &options);
            let jit = run_hosted_with(code, &options, None, &mut NoHost, &make);
            let t = tally.entry(n).or_default();
            t.0 += 1;
            t.1 += usize::from(passes(&jit, &case["expect"]));
            if fingerprint(&interp) == fingerprint(&jit) {
                t.2 += 1;
            } else if mismatches.len() < 40 {
                mismatches.push(format!(
                    "{id} v{n}: {code}\n--- interpreter\n{}\n--- jit\n{}\n",
                    fingerprint(&interp),
                    fingerprint(&jit)
                ));
            }
        }
    }
    let cov = coverage.into_inner();
    let (funcs, compiled) = functions.into_inner();
    let total = (cov.native + cov.helper + cov.interpreted).max(1) as f64;
    println!(
        "functions compiled: {compiled}/{funcs}; IR nodes: native {:.1}%, helper {:.1}%, \
         interpreted {:.1}%",
        100.0 * cov.native as f64 / total,
        100.0 * cov.helper as f64 / total,
        100.0 * cov.interpreted as f64 / total
    );
    for (v, (runs, pass, same)) in &tally {
        println!("v{v}: {runs} runs, jit pass {pass}, identical to interpreter {same}");
    }
    for m in &mismatches {
        println!("{m}");
    }
    assert!(
        mismatches.is_empty(),
        "the JIT diverges from the interpreter"
    );
    if filter.is_none() {
        for (v, min) in MIN_RATES {
            let (runs, pass, _) = tally.get(&v).copied().unwrap_or_default();
            let rate = 100.0 * pass as f64 / runs.max(1) as f64;
            assert!(rate >= min, "v{v}: jit pass rate {rate:.2}% < {min}%");
        }
    }
}

trait AddAssign {
    fn add_assign(&mut self, o: &Coverage);
}

impl AddAssign for Coverage {
    fn add_assign(&mut self, o: &Coverage) {
        self.native += o.native;
        self.helper += o.helper;
        self.interpreted += o.interpreted;
    }
}
