//! Prints the tree and diagnostics of a snippet: `cargo run --example dump -- [5] 'code'`.

use leekscript_syntax::{ParseOptions, Version, parse};

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let version = if args.first().is_some_and(|a| a == "5") {
        args.remove(0);
        Version::V5
    } else {
        Version::V4
    };
    let code = args.join(" ");
    let parsed = parse(&code, &ParseOptions::new(version));
    println!("{:#?}", parsed.program.statements);
    for d in &parsed.diagnostics {
        println!(
            "{:?} {} {:?} {:?} {:?}",
            d.severity,
            d.code,
            d.span,
            &code[d.span.start as usize..(d.span.end as usize).min(code.len())],
            d.params
        );
    }
}
