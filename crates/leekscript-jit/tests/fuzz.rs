//! Random differential testing: small programs generated from a seeded grammar (typed and
//! untyped locals, integer/real/boolean arithmetic with overflow and division by zero, arrays,
//! maps, objects, classes, loops with `break`/`continue`, functions, closures, recursion,
//! logs) run through the interpreter and the JIT under a small operation budget, for versions
//! 2 to 5; every observable must be identical.
//!
//! `FUZZ_COUNT=<n>` sets the number of programs per version (default 500), `FUZZ_SEED=<n>`
//! the first seed, `FUZZ_SHOW=<outcome>` prints the programs with that outcome (e.g.
//! `run TOO_MUCH_OPERATIONS`).

mod fuzzgen;

use leekscript_syntax::Version;
use leekscript_vm::{RunOptions, RunOutcome, run};

fn fingerprint(out: &RunOutcome) -> String {
    format!(
        "{:?}|{:?}|{}|{}|{:?}|{:?}",
        out.result,
        out.error,
        out.ops,
        out.ram,
        out.logs,
        out.diagnostics
            .iter()
            .map(|d| d.code.name())
            .collect::<Vec<_>>()
    )
}

#[test]
fn jit_matches_interpreter_on_random_programs() {
    let count: u64 = std::env::var("FUZZ_COUNT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(500);
    let first: u64 = std::env::var("FUZZ_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let mut failures = Vec::new();
    let mut ran = 0;
    let mut errors = 0;
    let mut outcomes = std::collections::BTreeMap::new();
    for version in [Version::V2, Version::V3, Version::V4, Version::V5] {
        for seed in first..first + count {
            let code = fuzzgen::program(seed, version);
            let options = RunOptions {
                version,
                max_ops: 20_011 + (seed % 13) as i64 * 41_017,
                max_ram: 200_000,
                ..RunOptions::default()
            };
            let a = run(&code, &options);
            let b = leekscript_jit::run(&code, &options);
            ran += 1;
            errors += usize::from(a.error.is_some() || a.compile_error().is_some());
            let why = match (a.compile_error(), &a.error) {
                (Some(d), _) => format!("compile {}", d.code.name()),
                (_, Some(e)) => format!("run {}", e.code.name()),
                _ => "ok".to_string(),
            };
            if std::env::var("FUZZ_SHOW").is_ok_and(|w| w == why) {
                println!("{why}:\n{code}\n{:?}", a.compile_error());
            }
            *outcomes.entry(why).or_insert(0usize) += 1;
            if fingerprint(&a) != fingerprint(&b) && failures.len() < 10 {
                failures.push(format!(
                    "v{} seed {seed}:\n{code}\n--- interpreter\n{}\n--- jit\n{}\n",
                    version.number(),
                    fingerprint(&a),
                    fingerprint(&b)
                ));
            }
        }
    }
    println!("{ran} programs ({errors} ending with an error): {outcomes:?}");
    for f in &failures {
        println!("{f}");
    }
    assert!(failures.is_empty(), "the JIT diverges from the interpreter");
}
