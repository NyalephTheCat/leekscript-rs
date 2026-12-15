//! The official compiler's code-size limits the analysis reports (checked on the Java
//! generator: farmer log `CODE_TOO_LARGE`).

use leekscript_analysis::analyze;
use leekscript_syntax::{ParseOptions, Severity, Span, Version, parse};

/// The spans of the `CODE_TOO_LARGE` errors of a v4 program.
fn too_large(code: &str) -> Vec<Span> {
    let parsed = parse(code, &ParseOptions::new(Version::V4));
    analyze(&parsed, code)
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == Severity::Error && d.code.name() == "CODE_TOO_LARGE")
        .map(|d| d.span)
        .collect()
}

/// `x == 0 ? 0 : x == 1 ? 1 : … : -1` with `n` ternaries.
fn chain(n: usize, parens: bool) -> String {
    let mut s = String::from("var x = 3\nreturn ");
    for i in 0..n {
        s += &format!("x == {i} ? {i} : ");
        if parens {
            s.push('(');
        }
    }
    s.push_str("-1");
    s.push_str(&")".repeat(if parens { n } else { 0 }));
    s
}

#[test]
fn ternaries_nested_through_branches_up_to_64() {
    for parens in [false, true] {
        assert!(too_large(&chain(64, parens)).is_empty());
        let code = chain(70, parens);
        let spans = too_large(&code);
        // Reported once, by the ternary reaching depth 65: the 6th from the outside.
        assert_eq!(spans.len(), 1, "{spans:?}");
        let at = code[spans[0].start as usize..].to_string();
        assert!(at.starts_with("x == 5 ?"), "{at}");
    }
    // A branch that is an operation holding a ternary does not count.
    let mut deep = String::from("var x = 3\nreturn ");
    for i in 0..70 {
        deep += &format!("x == {i} ? {i} : 1 + (");
    }
    deep.push_str("-1");
    deep.push_str(&")".repeat(70));
    assert!(too_large(&deep).is_empty());
}
