//! Charges and semantics of the reference implementation (LeekScript `bcc97d9`, the commit
//! the fight generator pins), checked against the Java oracle: comparisons of big integers,
//! built strings, string equality, hash-key lookups, the integer form of bitwise operators on
//! values not statically big, integer powers, division by zero, wide `randInt` bounds, exact
//! integer/real ordering, `search` positions, wide interval slices, object ids in JSON, v5
//! member visibility, pragmas in comments and strings, `@pure`, the place of `_` in `match`.
//!
//! Each case: version, code (`{K}` / `{L}`: two distinct 130-character strings of the same
//! length), and the oracle's result, operation count, run-time error, first compilation error
//! and first warning.

use leekscript_syntax::{Severity, Version};
use leekscript_vm::{RunOptions, run};

type Case = (
    u8,
    &'static str,
    Option<&'static str>,
    Option<i64>,
    Option<&'static str>,
    Option<&'static str>,
    Option<&'static str>,
);

const CASES: &[Case] = &[
    (
        4,
        r#"var a = (1L << 600) - 1L; var b = a + 0L; var o = getOperations(); var c = a == b; var d = a < b; var e = a != (1L << 1200); return [c, d, e, getOperations() - o]"#,
        Some(r#"[true, false, true, 74]"#),
        Some(248),
        None,
        None,
        None,
    ),
    (
        4,
        r#"var a = []; for (var i = 0; i < 40; i++) push(a, i); var o = getOperations(); var s = string(a); return [length(s), getOperations() - o]"#,
        Some(r#"[150, 220]"#),
        Some(423),
        None,
        None,
        None,
    ),
    (
        4,
        r#"var a = [[1, 2, 3], [4: 5], <6>, {x: 7}]; for (var i = 0; i < 20; i++) push(a, 100000 + i); var o = getOperations(); var s = string(a); var j = join(a, '; '); return [length(s), length(j), getOperations() - o]"#,
        Some(r#"[193, 191, 315]"#),
        Some(457),
        None,
        None,
        None,
    ),
    (
        4,
        r#"var x = '{K}'; var y = '{L}'; var o = getOperations(); var c = x == y; var d = x == x; return [c, d, getOperations() - o]"#,
        Some(r#"[false, true, 16]"#),
        Some(18),
        None,
        None,
        None,
    ),
    (
        4,
        r#"var x = '{K}'; var y = '{K}'; var o = getOperations(); var c = x == y; return [c, getOperations() - o]"#,
        Some(r#"[true, 10]"#),
        Some(12),
        None,
        None,
        None,
    ),
    (
        4,
        r#"var k = '{K}'; var m = [:]; var o = getOperations(); m[k] = 1; var v = m[k]; var c = k in m; var s = <>; setPut(s, k); return [v, c, getOperations() - o]"#,
        Some(r#"[1, true, 31]"#),
        Some(33),
        None,
        None,
        None,
    ),
    (
        4,
        r#"var b = 1L << 1100; var m = [b: 1]; var o = getOperations(); var v = m[b]; var c = inArray([1, b], b); return [v, c, getOperations() - o]"#,
        Some(r#"[1, true, 24]"#),
        Some(82),
        None,
        None,
        None,
    ),
    (
        4,
        r#"var s = '  ' + '{K}' + '  '; var o = getOperations(); var t = trim(s); var n = number('1234567890123456789012345678901234567890123456789012345678901234567'); return [length(t), getOperations() - o]"#,
        Some(r#"[130, 23]"#),
        Some(292),
        None,
        None,
        None,
    ),
    (
        4,
        r#"var x = (1L << 4096) + 1L; var o = getOperations(); var a = string(x); var p = getOperations(); var b = string(x); return [a == b, p - o, getOperations() - p]"#,
        Some(r#"[true, 183, 161]"#),
        Some(673),
        None,
        None,
        None,
    ),
    (
        4,
        r#"BigInteger x = 1L << 40000; var o = getOperations(); BigInteger a = x >> 20000; var p = getOperations(); BigInteger b = x << -20000; return [a == b, p - o, getOperations() - p]"#,
        Some(r#"[true, 334, 383]"#),
        Some(1378),
        None,
        None,
        None,
    ),
    (
        4,
        r#"var x = 1L << 70; var n = 2; return [x >> n, x << n, x | 1, x \ 4, x & 1L, (x + 0L) >> 2]"#,
        Some(r#"[0, 0, 1, 0, 0, 0]"#),
        Some(139),
        None,
        None,
        None,
    ),
    (
        4,
        r#"return [3 ** 39, (-3) ** 39, 7 ** 22, 2 ** 62, 3 ** 40]"#,
        Some(
            r#"[4052555153018976256, -4052555153018976256, 3909821048582988288, 4611686018427387904, 9223372036854775807]"#,
        ),
        Some(45),
        None,
        None,
        None,
    ),
    (
        4,
        r#"return 7 \ 0"#,
        None,
        Some(5),
        Some(r#"UNKNOWN_ERROR"#),
        None,
        None,
    ),
    (
        4,
        r#"return 7L % 0L"#,
        None,
        Some(41),
        Some(r#"UNKNOWN_ERROR"#),
        None,
        None,
    ),
    (
        4,
        r#"return [(-1L) ** 4294967296, (-1L) ** 4294967297, 0L ** 4294967296]"#,
        Some(r#"[1, -1, 1]"#),
        Some(126),
        None,
        None,
        None,
    ),
    (
        4,
        r#"var r = randInt(1 << 32, 1 << 33); var q = randInt(-4294967296, -4294967290); return [r >= 1 << 32 and r < 1 << 33, q >= -4294967296 and q < -4294967290]"#,
        Some(r#"[false, false]"#),
        Some(18),
        None,
        None,
        None,
    ),
    (
        4,
        r#"return [arraySort([9007199254740993, 9007199254740992.0, 9007199254740992]), arrayMin([9007199254740993, 9007199254740992.0])]"#,
        Some(r#"[[9007199254740993, 9.007199254740992E15, 9007199254740992], 9007199254740993]"#),
        Some(36),
        None,
        None,
        None,
    ),
    (
        4,
        r#"return [search([1, 2, 1], 1, 4294967296), search([1, 2, 1], 1, -4294967295), search([1, 2, 1], 1, 1)]"#,
        Some(r#"[0, 2, 2]"#),
        Some(31),
        None,
        None,
        None,
    ),
    (
        4,
        r#"return [1..5000000000][-2:]"#,
        Some(r#"[]"#),
        Some(2),
        None,
        None,
        Some(r#"NOT_INDEXABLE"#),
    ),
    (
        4,
        r#"class A { x = 1 } var t = [1]; var m = [1: 2]; var i = [1..2]; return [jsonEncode(new A()), jsonEncode(new A())]"#,
        Some(r#"["{"x":1}", "{"x":1}"]"#),
        Some(155),
        None,
        None,
        None,
    ),
    (
        5,
        r#"class A { private x = 1 public y = 2 } return [new A().keys(), A.fields, jsonEncode(new A())]"#,
        Some(r#"[["y"], ["y"], "{"y":2}"]"#),
        Some(81),
        None,
        None,
        Some(r#"CLASS_MEMBER_DOES_NOT_EXIST"#),
    ),
    (
        4,
        r#"var k = '{K}'; var m = [k: 1]; var o = getOperations(); var r = mapMerge([:], m); var d = setDifference(<k>, <k>); var u = arrayUnique([k, k]); var f = arrayFrequencies([k, k]); return getOperations() - o"#,
        Some(r#"53"#),
        Some(59),
        None,
        None,
        None,
    ),
    (
        4,
        r#"var b = 1L << 1100; var c = 1L << 1100; var o = getOperations(); var x = search([c, b], b, 0); var y = mapContains([1: c], b); return [x, y, getOperations() - o]"#,
        Some(r#"[0, true, 26]"#),
        Some(132),
        None,
        None,
        None,
    ),
    (
        5,
        r#"return [COLOR_BLACK, COLOR_ORANGE, COLOR_BROWN]"#,
        Some(r#"[0, 16753920, 10824234]"#),
        Some(6),
        None,
        None,
        None,
    ),
    (
        5,
        r#"class A { private m() { return 1 } public n() { return 2 } } var a = new A(); return [a['n'](), a['m'](), A.methods]"#,
        Some(r#"[2, null, ["n"]]"#),
        Some(10010),
        None,
        None,
        None,
    ),
    (
        4,
        r#"class A { private static s = 7 } return A['s']"#,
        Some(r#"7"#),
        Some(1),
        None,
        None,
        None,
    ),
    (
        4,
        r#"class A { m() { return this.m() } } any a = new A() return a.m()"#,
        None,
        None,
        Some(r#"UNKNOWN_ERROR"#),
        None,
        None,
    ),
    (
        4,
        r#"class U { integer r(Function<integer => integer> f) { return f(2) } } class E { static integer c(integer x) { return x * 3 } static f() { return new U().r(c) } } return E.f()"#,
        Some(r#"6"#),
        Some(5),
        None,
        None,
        None,
    ),
    (
        4,
        r#"class A { assert = 5 } return 1"#,
        None,
        None,
        None,
        Some(r#"VARIABLE_NAME_UNAVAILABLE"#),
        None,
    ),
    (
        4,
        r#"include('nope') return 1"#,
        None,
        None,
        None,
        Some(r#"AI_NOT_EXISTING"#),
        None,
    ),
    (
        4,
        r#"// @strict
/*
// @strict
*/
var s = 'a
// @strict
b'
return 1;"#,
        Some(r#"1"#),
        Some(1),
        None,
        None,
        Some(r#"UNUSED_VARIABLE"#),
    ),
    (
        4,
        r#"﻿// @version:2
var a = true return a AND a;"#,
        Some(r#"true"#),
        Some(2),
        None,
        None,
        None,
    ),
    (
        4,
        r#"global g = 0; function bump() { g = 1; return g } @pure function f() { return bump() } @pure function h(arr) { push(arr, 1); return arr } return [f(), h([])]"#,
        Some(r#"[1, [1]]"#),
        Some(11),
        None,
        None,
        Some(r#"ANNOTATION_NOT_PURE"#),
    ),
    // `_` is taken when no other arm matches, wherever it is written (2026-12-15).
    (
        5,
        r#"var r = []; for (var k in [7, 1, 3]) { r.push(match (k) { 1 => 'a', _ => 'd', 7 => 'b' }) } return r"#,
        Some(r#"["b", "a", "d"]"#),
        Some(23),
        None,
        None,
        None,
    ),
];

#[test]
fn reference_cases() {
    let k = "k".repeat(130);
    let l = format!("{}z", "k".repeat(129));
    for &(version, code, result, ops, error, compile_error, warning) in CASES {
        let code = code.replace("{K}", &k).replace("{L}", &l);
        let options = RunOptions {
            version: Version::from_number(u32::from(version)).expect("version"),
            ..RunOptions::default()
        };
        let out = run(&code, &options);
        let first = |s: Severity| {
            out.diagnostics
                .iter()
                .find(|d| d.severity == s)
                .map(|d| d.code.name())
        };
        assert_eq!(
            first(Severity::Error),
            compile_error,
            "compile error of {code}"
        );
        assert_eq!(first(Severity::Warning), warning, "warning of {code}");
        if compile_error.is_some() {
            continue;
        }
        assert_eq!(out.result.as_deref(), result, "result of {code}");
        assert_eq!(
            out.error.as_ref().map(|e| e.code.name()),
            error,
            "error of {code}"
        );
        // A stack overflow's count depends on the reference's JVM stack: not compared.
        if error != Some("UNKNOWN_ERROR") {
            assert_eq!(Some(out.ops), ops, "operations of {code}");
        }
    }
}
