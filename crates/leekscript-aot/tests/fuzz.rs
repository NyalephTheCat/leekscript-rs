//! Random differential testing through compiled plugins: the programs of the JIT's fuzz
//! generator (`leekscript-jit/tests/fuzzgen`) run through the interpreter and through
//! plugins (many programs per library) under a small operation budget, for versions 2 to 5;
//! every observable must be identical.
//!
//! `FUZZ_COUNT=<n>` sets the number of programs per version (default 500), `FUZZ_SEED=<n>`
//! the first seed.

#[path = "../../leekscript-jit/tests/fuzzgen/mod.rs"]
mod fuzzgen;

use std::path::Path;

use leekscript_aot::{BuildOptions, Plugin, PluginProgram, build};
use leekscript_syntax::Version;
use leekscript_vm::{CompileOptions, NoHost, RunOptions, RunOutcome, compile, run, run_ai};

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
fn plugins_match_interpreter_on_random_programs() {
    let count: u64 = std::env::var("FUZZ_COUNT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(500);
    let first: u64 = std::env::var("FUZZ_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("aot-fuzz");
    std::fs::create_dir_all(&dir).expect("directory");
    let mut failures = Vec::new();
    let mut ran = 0;
    for version in [Version::V2, Version::V3, Version::V4, Version::V5] {
        let seeds: Vec<u64> = (first..first + count).collect();
        let codes: Vec<String> = seeds
            .iter()
            .map(|&s| fuzzgen::program(s, version))
            .collect();
        let options: Vec<RunOptions> = seeds
            .iter()
            .map(|&seed| RunOptions {
                version,
                max_ops: 20_011 + (seed % 13) as i64 * 41_017,
                max_ram: 200_000,
                ..RunOptions::default()
            })
            .collect();
        let compiled: Vec<_> = codes
            .iter()
            .map(|c| compile(c, &CompileOptions::new().version(version)))
            .collect();
        let ok: Vec<usize> = (0..codes.len()).filter(|&i| compiled[i].is_ok()).collect();
        let names: Vec<String> = ok.iter().map(|i| format!("seed{}", seeds[*i])).collect();
        let programs: Vec<PluginProgram<'_>> = ok
            .iter()
            .zip(&names)
            .map(|(&i, n)| PluginProgram::from_compiled(n, &compiled[i]).expect("program"))
            .collect();
        let path = dir.join(format!(
            "v{}.{}",
            version.number(),
            leekscript_aot::LIBRARY_EXTENSION
        ));
        build(&programs, &path, &BuildOptions::default()).expect("build");
        let plugin = Plugin::open(&path, None).expect("load");
        let mut loaded = plugin.programs().iter();
        for i in 0..codes.len() {
            let a = run(&codes[i], &options[i]);
            let b = if compiled[i].is_ok() {
                let p = loaded.next().expect("program");
                let mut out = run_ai(p.ai(&options[i].ai_options()), &options[i], &mut NoHost);
                out.diagnostics = compiled[i].diagnostics.clone();
                out
            } else {
                RunOutcome {
                    diagnostics: compiled[i].diagnostics.clone(),
                    ..RunOutcome::default()
                }
            };
            ran += 1;
            if fingerprint(&a) != fingerprint(&b) && failures.len() < 10 {
                failures.push(format!(
                    "v{} seed {}:\n{}\n--- interpreter\n{}\n--- plugin\n{}\n",
                    version.number(),
                    seeds[i],
                    codes[i],
                    fingerprint(&a),
                    fingerprint(&b)
                ));
            }
        }
        drop(plugin);
        let _ = std::fs::remove_file(&path);
    }
    println!("{ran} programs");
    for f in &failures {
        println!("{f}");
    }
    assert!(failures.is_empty(), "plugins diverge from the interpreter");
}
