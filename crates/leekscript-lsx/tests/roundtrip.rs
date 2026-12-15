//! The printer's contract on the conformance corpus: every case that parses without error
//! prints to text that parses without error to the same tree (parentheses and braces aside).
//!
//! Needs `conformance/cases.json` (fetched locally, never committed); skipped without it.

use leekscript_lsx::normalize::canonical;
use leekscript_lsx::{PrintOptions, print_program};
use leekscript_syntax::{ParseOptions, Version, parse};

#[test]
fn conformance_roundtrip() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../conformance/cases.json");
    let Ok(text) = std::fs::read_to_string(path) else {
        eprintln!("skipped: no {path}");
        return;
    };
    let cases: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
    let verbose = std::env::var_os("ROUNDTRIP_VERBOSE").is_some();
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
            let options = ParseOptions::new(version);
            let first = parse(code, &options);
            if !first.is_ok() || first.version != version {
                continue;
            }
            checked += 1;
            let id = case["id"].as_str().unwrap_or("?");
            let printed = match print_program(&first.program, &PrintOptions { version }) {
                Ok(p) => p.text,
                Err(e) => {
                    failures.push(format!("v{n} {id}: print error {e}\n  {code}"));
                    continue;
                }
            };
            let second = parse(&printed, &options);
            if let Some(d) = second.first_error() {
                failures.push(format!(
                    "v{n} {id}: reparse error {:?}\n  in:  {code}\n  out: {printed}",
                    d.code
                ));
                continue;
            }
            if canonical(&first.program) != canonical(&second.program) {
                let detail = if verbose {
                    format!(
                        "\n  a: {}\n  b: {}",
                        canonical(&first.program),
                        canonical(&second.program)
                    )
                } else {
                    String::new()
                };
                failures.push(format!(
                    "v{n} {id}: different tree\n  in:  {code}\n  out: {printed}{detail}"
                ));
            }
        }
    }
    let shown: Vec<_> = failures.iter().take(40).cloned().collect();
    assert!(
        failures.is_empty(),
        "{} of {checked} cases fail:\n{}",
        failures.len(),
        shown.join("\n")
    );
    eprintln!("{checked} cases round-trip");
}
