//! Versions 1–3 (legacy spec): results and operation counts checked against the oracle.

use leekscript_syntax::Version;
use leekscript_vm::{RunOptions, run};

fn check(version: Version, code: &str, result: &str, ops: i64) {
    let out = run(
        code,
        &RunOptions {
            version,
            ..RunOptions::default()
        },
    );
    assert_eq!(out.result.as_deref(), Some(result), "{code}");
    assert_eq!(out.ops, ops, "ops of {code}");
}

#[test]
fn legacy_arrays() {
    for v in [Version::V1, Version::V2, Version::V3] {
        check(
            v,
            "var a = [1, 2, 3]; a[1.7] = 9; a[true] = 8; a[null] = 7; return a",
            "[7, 8, 3]",
            26,
        );
        check(
            v,
            "var a = []; a[-3] = 1; push(a, 2); return a",
            "[-3 : 1, 0 : 2]",
            12,
        );
        check(
            v,
            "var a = ['x': 1, 0: 5, 1: 6]; return [pop(a), shift(a), a]",
            "[6, 1, [5]]",
            48,
        );
        check(
            v,
            "var a = ['k': 1]; return ['k' in a, 1 in a]",
            "[false, true]",
            25,
        );
        check(
            v,
            "return ['a': 1] + ['a': 2, 'b': 3]",
            "[\"a\" : 2, \"b\" : 3]",
            42,
        );
        check(
            v,
            "return [search([1, 2, 3], 5), search([1, 2, 3], 2, 1)]",
            "[null, 1]",
            47,
        );
        check(
            v,
            "var t = [3, 1, 2]; sort(t, 7); return t",
            "[0 : 3, 2 : 2, 1 : 1]",
            34,
        );
        check(v, "return string(['k': 'v'])", "\"[k : v]\"", 17);
    }
}

#[test]
fn version1_cells() {
    let v = Version::V1;
    check(v, "var a = [1, 2, 3]; var b = a; return 0", "0", 41);
    check(
        v,
        "var a = [1]; var b; b = a; push(b, 2); return [a, b]",
        "[[1, 2], <...>]",
        25,
    );
    check(
        v,
        "function f(@x) { x = 5 } var t = [1, 2]; f(t[0]); return t",
        "[5, 2]",
        16,
    );
    check(
        v,
        "global g = [1]; function f() { return g } var b = f(); push(b, 2); return g",
        "[1]",
        23,
    );
    check(
        v,
        "var a = 1; var b = 0; var g = function() { return b }; b = @a; a = 7; return g()",
        "7",
        6,
    );
    check(
        v,
        "var t = [1, 2]; arrayMap(t, function(@v) { v = 0 }); return t",
        "[0, 0]",
        31,
    );
    check(
        v,
        "return arrayFoldLeft([1, 2], function(a, v) { push(a, v); return a }, [])",
        "[1, 2]",
        42,
    );
    check(v, "var a = [] push(a, a) return a", "[[]]", 7);
}

#[test]
fn version1_numbers() {
    let v = Version::V1;
    check(
        v,
        "return [cos(0), 15 / 3, 1 / 0, 0.0005, -0.0, 1e3]",
        "[1, 5, null, 0,001, -0, 1\u{202f}000]",
        10044,
    );
    check(v, "var x = 1.5; x ^= 2; return x", "2,25", 8);
    check(v, "var z = 0; return 5 % z", "null", 10006);
}
