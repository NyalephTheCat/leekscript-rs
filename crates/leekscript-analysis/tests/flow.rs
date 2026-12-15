//! Flow mode narrowing (`analyze_flow`): code proven safe by a check does not warn, while the
//! reference mode (`analyze`, identical to the official compiler) still does; and narrowings
//! widen back where they no longer hold.

use leekscript_analysis::{analyze, analyze_flow};
use leekscript_syntax::{ParseOptions, Version, parse};

const PRELUDE: &str = "class N { N? next = null; integer v = 0 }
class M extends N {}
function maybe() -> N? { return null }
function num() -> integer|real|null { return null }
function arr() -> Array<integer>? { return null }
function mixed() -> string|Array<integer> { return \"\" }
function isM(x) -> x is M { return x instanceof M }
";

/// The warning and error codes of a strict v5 program (unused names aside), in reference
/// mode and in flow mode.
fn codes(body: &str) -> (Vec<String>, Vec<String>) {
    let code = format!("{PRELUDE}{body}");
    let parsed = parse(
        &code,
        &ParseOptions {
            version: Version::V5,
            strict: true,
            allow_unreleased: true,
            lsx: false,
        },
    );
    let keep = |a: leekscript_analysis::Analysis| -> Vec<String> {
        a.diagnostics
            .into_iter()
            .map(|d| d.code.name().to_string())
            .filter(|c| !c.starts_with("UNUSED_"))
            .collect()
    };
    (
        keep(analyze(&parsed, &code)),
        keep(analyze_flow(&parsed, &code, None)),
    )
}

/// Warns in reference mode, not in flow mode.
#[track_caller]
fn narrowed(body: &str, code: &str) {
    let (reference, flow) = codes(body);
    assert!(
        reference.iter().any(|c| c == code),
        "reference mode should warn {code}: {reference:?}\n{body}"
    );
    assert!(
        flow.is_empty(),
        "flow mode should not warn: {flow:?}\n{body}"
    );
}

/// Does not warn in flow mode (a form the reference mode knows too).
#[track_caller]
fn safe(body: &str) {
    let (_, flow) = codes(body);
    assert!(
        flow.is_empty(),
        "flow mode should not warn: {flow:?}\n{body}"
    );
}

/// Warns in flow mode too (the narrowing does not hold there).
#[track_caller]
fn still_warns(body: &str, code: &str) {
    let (_, flow) = codes(body);
    assert!(
        flow.iter().any(|c| c == code),
        "flow mode should warn {code}: {flow:?}\n{body}"
    );
}

const FIELD: &str = "DANGEROUS_CONVERSION_VARIABLE";
const INDEX: &str = "MAY_NOT_BE_INDEXABLE";

#[test]
fn reference_forms_still_work() {
    let (r, f) = codes("N? n = maybe(); if (n != null) { integer z = n.v }");
    assert!(r.is_empty() && f.is_empty(), "{r:?} {f:?}");
    let (r, f) = codes("N? n = maybe(); if (n == null) return; integer z = n.v");
    assert!(r.is_empty() && f.is_empty(), "{r:?} {f:?}");
}

#[test]
fn truthiness() {
    narrowed("N? n = maybe(); if (n) { integer z = n.v }", FIELD);
    narrowed("N? n = maybe(); if (!n) return; integer z = n.v", FIELD);
    narrowed("N? n = maybe(); integer z = n ? n.v : 0", FIELD);
    narrowed(
        "N? n = maybe(); var ok = n && n.v > 0; integer z = 0; if (n) z = n.v",
        FIELD,
    );
    narrowed("Array<integer>? a = arr(); if (a) { var x = a[0] }", INDEX);
}

#[test]
fn type_of_checks() {
    narrowed(
        "var a = arr(); if (typeOf(a) == TYPE_ARRAY) { var x = a[0] }",
        INDEX,
    );
    narrowed(
        "var a = arr(); if (typeOf(a) != TYPE_ARRAY) return; var x = a[0]",
        INDEX,
    );
    // The other members when false.
    narrowed(
        "var x = mixed(); if (typeOf(x) == TYPE_ARRAY) { var e = x[0] } else { string s = x }",
        FIELD,
    );
}

#[test]
fn instanceof_and_guards() {
    safe("var n = maybe(); if (n instanceof N) { integer z = n.v }");
    // When false: not that class (nor a subclass).
    narrowed(
        "N|string|null x = null; if (x instanceof N) return; if (x != null) { string s = x }",
        FIELD,
    );
    narrowed("var n = maybe(); if (isM(n)) { integer z = n.v }", FIELD);
}

#[test]
fn logical_operators_and_ternaries() {
    safe("N? n = maybe(); if (n != null && n.v > 0) { integer z = n.v }");
    safe("N? n = maybe(); if (n == null || n.v > 0) return; integer z = n.v");
    safe("N? n = maybe(); integer z = n == null ? 0 : n.v");
    // Narrowed by both sides of `||`.
    narrowed(
        "N? a = maybe(); if (typeOf(a) == TYPE_OBJECT || a instanceof M) { integer z = a.v }",
        FIELD,
    );
}

#[test]
fn assignments() {
    narrowed("N? n = maybe(); n = new N(); integer z = n.v", FIELD);
    narrowed(
        "N? n = maybe(); if (n == null) { n = new N() } integer z = n.v",
        FIELD,
    );
    narrowed(
        "N? n = maybe(); if (n == null) { n = new M() } else { n = n.next ?? new N() } integer z = n.v",
        FIELD,
    );
    // Widened again by an assignment of a nullable value.
    still_warns(
        "N? n = maybe(); if (n != null) { n = maybe(); integer z = n.v }",
        FIELD,
    );
}

#[test]
fn loops() {
    narrowed(
        "N? c = maybe(); while (c != null) { integer z = c.v; c = c.next }",
        FIELD,
    );
    narrowed(
        "N? c = maybe(); while (c == null) { c = maybe() } integer z = c.v",
        FIELD,
    );
    narrowed(
        "N? c = maybe(); for (var i = 0; c != null && i < 9; i++) { integer z = c.v }",
        FIELD,
    );
    narrowed(
        "N? c = maybe(); do { c = maybe() } while (c == null); integer z = c.v",
        FIELD,
    );
    // A `break` leaves the loop with the condition true.
    still_warns(
        "N? c = maybe(); while (c == null) { if (num() == 1) break; c = maybe() } integer z = c.v",
        FIELD,
    );
    // What the body assigns does not hold at the top of the next iteration.
    still_warns(
        "N? c = maybe(); if (c != null) { for (var i = 0; i < 3; i++) { integer z = c.v; c = maybe() } }",
        FIELD,
    );
}

#[test]
fn unions() {
    safe("var x = num(); if (x != null) { real y = x }");
    narrowed(
        "var x = num(); if (typeOf(x) == TYPE_NUMBER) { real y = x }",
        "DANGEROUS_CONVERSION_VARIABLE",
    );
}

#[test]
fn join_points_widen() {
    // Narrowed in one branch only.
    still_warns(
        "N? n = maybe(); if (num() == 1) { n = new N() } integer z = n.v",
        FIELD,
    );
    // Both branches narrow: holds after.
    narrowed(
        "N? n = maybe(); if (num() == 1) { n = new N() } else { n = new M() } integer z = n.v",
        FIELD,
    );
    // An outer narrowing undone in a branch.
    still_warns(
        "N? n = maybe(); if (n != null) { if (num() == 1) { n = maybe() } integer z = n.v }",
        FIELD,
    );
    // An outer narrowing undone only in a branch that returns.
    narrowed(
        "N? n = maybe(); if (n != null) { if (num() == 1) { n = maybe(); return } integer z = n.v }",
        FIELD,
    );
}
