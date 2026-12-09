//! Interpreter vs JIT on loop-heavy snippets and on the conformance suite.
//!
//! `cargo run --release -p leekscript-jit --example bench`

use std::path::PathBuf;
use std::time::{Duration, Instant};

use leekscript_jit::ExecMode;
use leekscript_syntax::Version;
use leekscript_vm::{AiOptions, CompileOptions, NoHost, RunOptions, compile};

const SNIPPETS: &[(&str, &str)] = &[
    (
        "int loop",
        "var s = 0 for (var i = 0; i < 3000000; i++) { s += i * 2 % 7 } return s",
    ),
    (
        "nested real",
        "var s = 0.5 for (var i = 0; i < 1000; i++) { for (var j = 0; j < 1000; j++) { s = s * 0.999 + j / 3 } } return s",
    ),
    (
        "fib",
        "function fib(integer n) -> integer { return n < 2 ? n : fib(n - 1) + fib(n - 2) } return fib(25)",
    ),
    (
        "array sum",
        "var a = [] for (var i = 0; i < 200000; i++) { push(a, i) } var s = 0 for (var x in a) { s += x } for (var i = 0; i < count(a); i++) { s += a[i] } return s",
    ),
    (
        "map/strings",
        "var m = [:] for (var i = 0; i < 50000; i++) { m['k' + (i % 100)] = i } var t = 0 for (var k : var v in m) { t += v + length(k) } return t",
    ),
    (
        "objects",
        "class P { x = 0 y = 0 constructor(a, b) { this.x = a this.y = b } dist(o) { return abs(this.x - o.x) + abs(this.y - o.y) } }
         var ps = [] for (var i = 0; i < 300; i++) { push(ps, new P(i % 17, i % 23)) }
         var best = 0 for (var a in ps) { for (var b in ps) { var d = a.dist(b) if (d > best) best = d } } return best",
    ),
];

fn time(mode: ExecMode, source: &str) -> (Duration, String, i64) {
    let compiled = compile(source, &CompileOptions::new().version(Version::V4));
    let mut ai = mode.ai(&compiled, &AiOptions::default()).expect("compiles");
    let start = Instant::now();
    let out = ai.run_turn(&mut NoHost, i64::MAX / 2);
    (start.elapsed(), format!("{:?}", out.result), out.ops)
}

fn main() {
    println!(
        "{:<14} {:>12} {:>12} {:>8}",
        "snippet", "interp", "jit", "speedup"
    );
    for (name, src) in SNIPPETS {
        let (ti, ri, oi) = time(ExecMode::Interp, src);
        let (tj, rj, oj) = time(ExecMode::Jit, src);
        assert_eq!((ri, oi), (rj, oj), "{name}: results differ");
        println!(
            "{name:<14} {:>10.1}ms {:>10.1}ms {:>7.2}x",
            ti.as_secs_f64() * 1e3,
            tj.as_secs_f64() * 1e3,
            ti.as_secs_f64() / tj.as_secs_f64()
        );
    }
    // The conformance suite (compilation included, as `run` does).
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let Ok(text) = std::fs::read_to_string(root.join("conformance/cases.json")) else {
        return;
    };
    let cases: Vec<serde_json::Value> = serde_json::from_str(&text).expect("cases");
    let mut runs = Vec::new();
    for case in &cases {
        let min = case["min_version"].as_u64().unwrap_or(1) as u32;
        let max = case["max_version"].as_u64().unwrap_or(5) as u32;
        for v in min.max(2)..=max.min(5) {
            let options = RunOptions {
                version: Version::from_number(v).expect("version"),
                strict: case["strict"].as_bool().unwrap_or(false),
                max_ops: 200_000_000,
                ..RunOptions::default()
            };
            runs.push((case["code"].as_str().unwrap_or("").to_string(), options));
        }
    }
    let start = Instant::now();
    for (code, o) in &runs {
        leekscript_vm::run(code, o);
    }
    let ti = start.elapsed();
    let start = Instant::now();
    for (code, o) in &runs {
        leekscript_jit::run(code, o);
    }
    let tj = start.elapsed();
    println!(
        "conformance v2-v5 ({} runs, compile included): interp {:.2}s, jit {:.2}s",
        runs.len(),
        ti.as_secs_f64(),
        tj.as_secs_f64()
    );
}
