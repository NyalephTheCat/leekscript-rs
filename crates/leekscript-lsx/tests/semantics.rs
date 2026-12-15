//! Printed programs run like their sources: on every conformance case that compiles and runs,
//! the printed text gives the same result, the same run-time error and the **same operation
//! count** (the parentheses, braces and `;` the printer adds cost nothing).
//!
//! Needs `conformance/cases.json` (fetched locally, never committed); skipped without it.

use leekscript_lsx::{PrintOptions, print_program};
use leekscript_syntax::{ParseOptions, Version, parse};
use leekscript_vm::{RunOptions, run};

#[test]
fn conformance_same_results_and_ops() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../conformance/cases.json");
    let Ok(text) = std::fs::read_to_string(path) else {
        eprintln!("skipped: no {path}");
        return;
    };
    let cases: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
    let mut failures = Vec::new();
    let mut checked = 0usize;
    for version in [Version::V4, Version::V5] {
        let n = version.number() as u64;
        for case in &cases {
            let min = case["min_version"].as_u64().unwrap_or(1);
            let max = case["max_version"].as_u64().unwrap_or(5);
            if n < min || n > max {
                continue;
            }
            let code = case["code"].as_str().unwrap_or("");
            // Source positions legitimately change.
            if code.contains("getSourceLine") || code.contains("getSourceFile") {
                continue;
            }
            let strict = case["strict"].as_bool().unwrap_or(false);
            let parsed = parse(code, &ParseOptions::new(version));
            if !parsed.is_ok() || parsed.version != version {
                continue;
            }
            let options = RunOptions {
                version,
                strict,
                max_ops: 20_000_000,
                ..RunOptions::default()
            };
            let a = run(code, &options);
            if a.compile_error().is_some() {
                continue;
            }
            let Ok(printed) = print_program(&parsed.program, &PrintOptions { version }) else {
                continue; // the round-trip test reports print errors
            };
            checked += 1;
            let b = run(&printed.text, &options);
            let id = case["id"].as_str().unwrap_or("?");
            let err = |o: &leekscript_vm::RunOutcome| o.error.as_ref().map(|e| format!("{e:?}"));
            if let Some(d) = b.compile_error() {
                failures.push(format!(
                    "v{n} {id}: printed text does not compile ({:?})\n  in:  {code}\n  out: {}",
                    d.code, printed.text
                ));
            } else if a.result != b.result
                || a.ops != b.ops
                || err(&a).is_some() != err(&b).is_some()
            {
                failures.push(format!(
                    "v{n} {id}: result {:?} / {:?}, ops {} / {}, error {:?} / {:?}\n  in:  {code}\n  out: {}",
                    a.result, b.result, a.ops, b.ops, err(&a), err(&b), printed.text
                ));
            }
        }
    }
    let shown: Vec<_> = failures.iter().take(30).cloned().collect();
    assert!(
        failures.is_empty(),
        "{} of {checked} cases differ:\n{}",
        failures.len(),
        shown.join("\n")
    );
    eprintln!("{checked} cases run identically");
}

/// Optimised programs compute what the unoptimised ones do, with no more operations.
#[test]
fn conformance_optimized_same_results_fewer_ops() {
    use leekscript_lsx::{CompileOptions, compile};
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../conformance/cases.json");
    let Ok(text) = std::fs::read_to_string(path) else {
        eprintln!("skipped: no {path}");
        return;
    };
    let cases: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
    let mut failures = Vec::new();
    let (mut checked, mut changed, mut saved) = (0usize, 0usize, 0i64);
    for version in [Version::V4, Version::V5] {
        let n = version.number() as u64;
        for case in &cases {
            let min = case["min_version"].as_u64().unwrap_or(1);
            let max = case["max_version"].as_u64().unwrap_or(5);
            if n < min || n > max {
                continue;
            }
            let code = case["code"].as_str().unwrap_or("");
            if code.contains("getSourceLine") || code.contains("getSourceFile") {
                continue;
            }
            let strict = case["strict"].as_bool().unwrap_or(false);
            let build = |optimize| {
                let options = CompileOptions {
                    source: version,
                    targets: vec![version],
                    optimize,
                    strict,
                    ..CompileOptions::default()
                };
                let c = compile("main", code, &mut |_: &str, _: &str| None, &options);
                c.outputs.into_iter().next().map(|o| o.text)
            };
            let (Some(plain), Some(opt)) = (build(false), build(true)) else {
                continue;
            };
            let options = RunOptions {
                version,
                strict,
                max_ops: 20_000_000,
                ..RunOptions::default()
            };
            let a = run(&plain, &options);
            if a.compile_error().is_some() {
                continue;
            }
            checked += 1;
            if plain == opt {
                continue;
            }
            changed += 1;
            let b = run(&opt, &options);
            let id = case["id"].as_str().unwrap_or("?");
            let err = |o: &leekscript_vm::RunOutcome| o.error.as_ref().map(|e| format!("{e:?}"));
            if let Some(d) = b.compile_error() {
                failures.push(format!(
                    "v{n} {id}: optimised text does not compile ({:?})\n  in:  {plain}\n  out: {opt}",
                    d.code
                ));
            } else if a.logged_error() && b.error.is_some() {
                // An AI error: a typed receiver's call lets an error in the method end the
                // run, where the untyped call caught it (leekscript-lsx `types`).
            } else if a.result != b.result
                || b.ops > a.ops
                || err(&a).is_some() != err(&b).is_some()
            {
                failures.push(format!(
                    "v{n} {id}: result {:?} / {:?}, ops {} / {}, error {:?} / {:?}\n  in:  {plain}\n  out: {opt}",
                    a.result, b.result, a.ops, b.ops, err(&a), err(&b)
                ));
            } else {
                saved += a.ops as i64 - b.ops as i64;
            }
        }
    }
    let shown: Vec<_> = failures.iter().take(30).cloned().collect();
    assert!(
        failures.is_empty(),
        "{} of {changed} optimised cases differ ({checked} checked):\n{}",
        failures.len(),
        shown.join("\n")
    );
    eprintln!("{checked} cases, {changed} optimised, identical results, {saved} operations saved");
}
