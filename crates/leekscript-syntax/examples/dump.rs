//! Prints the tree and diagnostics of a snippet: `cargo run --example dump -- [1-5] 'code'`
//! (version 4 by default).

use leekscript_syntax::{ParseOptions, Version, parse};

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let version = match args
        .first()
        .and_then(|a| a.parse().ok())
        .and_then(Version::from_number)
    {
        Some(v) => {
            args.remove(0);
            v
        }
        None => Version::V4,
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
