//! Runs a snippet: `cargo run -p leekscript-vm --example run -- [1|2|3|4|5] [strict] 'code'`.

use leekscript_syntax::{LineIndex, Version};
use leekscript_vm::{RunOptions, run};

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut options = RunOptions::default();
    while let Some(a) = args.first() {
        match a.as_str() {
            "1" => options.version = Version::V1,
            "2" => options.version = Version::V2,
            "3" => options.version = Version::V3,
            "4" => options.version = Version::V4,
            "5" => options.version = Version::V5,
            "strict" => options.strict = true,
            _ => break,
        }
        args.remove(0);
    }
    let code = args.join(" ");
    let out = run(&code, &options);
    let index = LineIndex::new(&code);
    let at = |o: u32| index.line_col(&code, o as usize);
    for d in &out.diagnostics {
        let (s, e) = (at(d.span.start), at(d.span.end.max(d.span.start + 1) - 1));
        println!(
            "{:?} {} {}:{}-{}:{} {:?}",
            d.severity,
            d.code.name(),
            s.line,
            s.column,
            e.line,
            e.column,
            d.params
        );
    }
    println!("result: {:?}", out.result);
    println!("error: {:?}", out.error.as_ref().map(|e| e.to_string()));
    println!("ops: {} ram: {}", out.ops, out.ram);
    for l in &out.logs {
        println!("log: {l:?}");
    }
}
