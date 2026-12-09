//! Runs one snippet many times in one mode (for profilers).
//!
//! `cargo run --release -p leekscript-jit --example profile -- jit|interp <file> [repeat]`

use leekscript_jit::ExecMode;
use leekscript_syntax::Version;
use leekscript_vm::{AiOptions, CompileOptions, NoHost, compile};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = if args.get(1).map(String::as_str) == Some("jit") {
        ExecMode::Jit
    } else {
        ExecMode::Interp
    };
    let source = std::fs::read_to_string(&args[2]).expect("source");
    let repeat: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1);
    let compiled = compile(&source, &CompileOptions::new().version(Version::V4));
    let mut ai = mode.ai(&compiled, &AiOptions::default()).expect("compiles");
    let start = std::time::Instant::now();
    let mut ops = 0;
    for _ in 0..repeat {
        ops += ai.run_turn(&mut NoHost, i64::MAX / 2).ops;
    }
    eprintln!("{:?} ops {ops} in {:?}", mode, start.elapsed());
}
