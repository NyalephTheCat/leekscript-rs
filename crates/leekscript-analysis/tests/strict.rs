//! Strict mode typing of untyped variables, checked against the official compiler's answers
//! (`cargo xtask oracle eval --strict`).

use leekscript_analysis::analyze;
use leekscript_syntax::{ParseOptions, Severity, Version, parse};

/// The (code, params) of the errors of a strict v4 program.
fn errors(code: &str) -> Vec<(String, Vec<String>)> {
    let parsed = parse(
        code,
        &ParseOptions {
            version: Version::V4,
            strict: true,
            allow_unreleased: true,
            lsx: false,
        },
    );
    analyze(&parsed, code)
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| (d.code.name().to_string(), d.params))
        .collect()
}

fn incompatible(params: &[&str]) -> Vec<(String, Vec<String>)> {
    vec![(
        "ASSIGNMENT_INCOMPATIBLE_TYPE".into(),
        params.iter().map(|p| p.to_string()).collect(),
    )]
}

#[test]
fn counting_loop_variables_have_their_initial_type() {
    // A `var` initialised with null only takes null; the loop variable is an integer.
    assert_eq!(
        errors(
            "function f(integer a) { var best = null; for (var d = 5; d >= 1; d--) { \
             if (a > d) best = d; break; } return best; } return f(3);"
        ),
        incompatible(&["d", "integer", "best", "null"])
    );
    assert_eq!(
        errors("for (var i = 0; i < 3; i++) { i = 'x' } return 1;"),
        incompatible(&["'x'", "string", "i", "integer"])
    );
    assert_eq!(
        errors("for (var x = null; x == null; x = 1) {} return 1;"),
        incompatible(&["1", "integer", "x", "null"])
    );
    assert_eq!(
        errors(
            "function f() { var line = null; for (var k = 0; k < 4 && line == null; k++) \
             line = [k]; return line; } return f();"
        ),
        incompatible(&["[k]", "Array<integer>", "line", "null"])
    );
    // Accepted by the official compiler.
    assert!(errors("var t = 0; for (var i = 0; i < 3; i++) { t += i } return t;").is_empty());
    assert!(errors("for (var i = 1.5; i < 3; i++) { i = 2 } return 1;").is_empty());
    assert!(errors("var a = [1]; for (var i = 0; i < 3; i++) { a = [i] } return a;").is_empty());
}
