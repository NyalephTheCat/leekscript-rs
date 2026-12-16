//! Behaviour changes of LeekScript `0f6156d` (the commit the fight generator `b53ce39` pins)
//! since `bcc97d9`, checked against the Java oracle with our own probes: string costs
//! recalibrated on measured time (`substring`, `split`, `toUpper` / `toLower`, `startsWith` /
//! `endsWith`, `fromCodePoint`), v5 `new Array(n[, value])`, the v4 strict boxed comparison
//! of array-element calls, v5 overloads chosen at run time on unions of numbers.
//!
//! Each case: version, strict mode, code, and the oracle's result, operation count, run-time
//! error, first compilation error and first warning.

use leekscript_syntax::{Severity, Version};
use leekscript_vm::{RunOptions, run};

type Case = (
    u8,
    bool,
    &'static str,
    Option<&'static str>,
    Option<i64>,
    Option<&'static str>,
    Option<&'static str>,
    Option<&'static str>,
);

#[rustfmt::skip]
const CASES: &[Case] = &[
    // substring
    (1, false, r#"var t = getOperations() var r = substring('bonjour', 2, 3) return [getOperations() - t, r]"#, Some(r#"[13, "njo"]"#), Some(20), None, None, None),
    (4, false, r#"var t = getOperations() var r = substring('bonjour', 2, 3) return [getOperations() - t, r]"#, Some(r#"[13, "njo"]"#), Some(13), None, None, None),
    (4, false, r#"var t = getOperations() var r = substring('bonjour', 2) return [getOperations() - t, r]"#, Some(r#"[14, "njour"]"#), Some(14), None, None, None),
    (4, false, r#"var s = 'abcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghij' var t = getOperations() var r = substring(s, 10) return [getOperations() - t, length(r)]"#, Some(r#"[36, 90]"#), Some(38), None, None, None),
    (4, false, r#"var s = 'abcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghij' var t = getOperations() var r = substring(s, 3, 50) return [getOperations() - t, length(r)]"#, Some(r#"[26, 50]"#), Some(28), None, None, None),
    (4, false, r#"var t = getOperations() var r = substring('bonjour', 9) return [getOperations() - t, r]"#, Some(r#"[13, null]"#), Some(13), None, None, None),
    (4, false, r#"var t = getOperations() var r = substring('bonjour', 2, 10) return [getOperations() - t, r]"#, Some(r#"[13, null]"#), Some(13), None, None, None),
    (4, false, r#"var t = getOperations() var r = substring('bonjour', 2, -1) return [getOperations() - t, r]"#, Some(r#"[13, null]"#), Some(13), None, None, None),
    (5, false, r#"var t = getOperations() var r = 'hello'.substring(1, 3) return [getOperations() - t, r]"#, Some(r#"[13, "ell"]"#), Some(13), None, None, None),
    // split
    (1, false, r#"var t = getOperations() var r = split('a,b,c', ',') return [getOperations() - t, r]"#, Some(r#"[114, ["a", "b", "c"]]"#), Some(121), None, None, None),
    (4, false, r#"var t = getOperations() var r = split('a,b,c', ',') return [getOperations() - t, r]"#, Some(r#"[105, ["a", "b", "c"]]"#), Some(105), None, None, None),
    (4, false, r#"var t = getOperations() var r = split('hello', '') return [getOperations() - t, r]"#, Some(r#"[165, ["h", "e", "l", "l", "o"]]"#), Some(165), None, None, None),
    (4, false, r#"var t = getOperations() var r = split('a,b,c,d', ',', 2) return [getOperations() - t, r]"#, Some(r#"[77, ["a", "b,c,d"]]"#), Some(77), None, None, None),
    (5, false, r#"var t = getOperations() var r = 'a b'.split(' ') return [getOperations() - t, r]"#, Some(r#"[73, ["a", "b"]]"#), Some(73), None, None, None),
    // case
    (4, false, r#"var t = getOperations() var r = toUpper('abc') return [getOperations() - t, r]"#, Some(r#"[13, "ABC"]"#), Some(13), None, None, None),
    (4, false, r#"var t = getOperations() var r = toUpper('été') return [getOperations() - t, r]"#, Some(r#"[29, "ÉTÉ"]"#), Some(29), None, None, None),
    (1, false, r#"var t = getOperations() var r = toLower('ÉTÉ ÀB') return [getOperations() - t, r]"#, Some(r#"[40, "été àb"]"#), Some(47), None, None, None),
    // prefix
    (4, false, r#"var s = 'abcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghij' var t = getOperations() var r = startsWith(s, 'abc') return [getOperations() - t, r]"#, Some(r#"[13, true]"#), Some(14), None, None, None),
    (4, false, r#"var s = 'abcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghijabcdefghij' var t = getOperations() var r = endsWith(s, 'hij') return [getOperations() - t, r]"#, Some(r#"[13, true]"#), Some(14), None, None, None),
    (4, false, r#"var t = getOperations() var r = startsWith('ab', 'abcdef') return [getOperations() - t, r]"#, Some(r#"[12, false]"#), Some(12), None, None, None),
    // codepoint
    (4, false, r#"var t = getOperations() var r = fromCodePoint(65) return [getOperations() - t, r]"#, Some(r#"[19, "A"]"#), Some(19), None, None, None),
    // newarray
    (5, false, r#"return new Array(3)"#, Some(r#"[null, null, null]"#), Some(3), None, None, None),
    (5, false, r#"return new Array(3, 1)"#, Some(r#"[1, 1, 1]"#), Some(3), None, None, None),
    (5, false, r#"return new Array(-2, 1)"#, Some(r#"[]"#), Some(0), None, None, None),
    (5, false, r#"return new Array(2.7, 'x')"#, Some(r#"["x", "x"]"#), Some(2), None, None, None),
    (5, false, r#"return new Array(true, 4)"#, Some(r#"[4]"#), Some(1), None, None, Some(r#"WRONG_ARGUMENT_TYPE"#)),
    (5, false, r#"return new Array('2', 0)"#, Some(r#"[0, 0]"#), Some(3), None, None, Some(r#"WRONG_ARGUMENT_TYPE"#)),
    (5, false, r#"return new Array(null)"#, None, Some(0), Some(r#"IMPOSSIBLE_CAST"#), None, Some(r#"WRONG_ARGUMENT_TYPE"#)),
    (5, false, r#"Array<integer> a = new Array(2, 7) return a"#, Some(r#"[7, 7]"#), Some(3), None, None, None),
    (5, false, r#"Array<real> a = new Array(2, 1) return a"#, Some(r#"[1.0, 1.0]"#), Some(3), None, None, None),
    (5, false, r#"Array<integer> a = new Array(2) return a"#, Some(r#"[null, null]"#), Some(3), None, None, None),
    (5, false, r#"Array<integer?> a = new Array(2) return a"#, Some(r#"[null, null]"#), Some(3), None, None, None),
    (5, false, r#"var C = Array return new C(2, 0)"#, Some(r#"[0, 0]"#), Some(3), None, None, None),
    (5, false, r#"var t = getOperations() var a = new Array(50, 0) return getOperations() - t"#, Some(r#"55"#), Some(55), None, None, None),
    (5, false, r#"return new Array(1, 2, 3)"#, None, None, None, Some(r#"UNKNOWN_CONSTRUCTOR"#), Some(r#"INCOMPATIBLE_TYPE"#)),
    (5, false, r#"return new Map(1)"#, None, None, None, Some(r#"UNKNOWN_CONSTRUCTOR"#), Some(r#"INCOMPATIBLE_TYPE"#)),
    (5, false, r#"return new Array([1, 2], 0)"#, Some(r#"[0, 0]"#), Some(6), None, None, Some(r#"WRONG_ARGUMENT_TYPE"#)),
    (4, false, r#"return new Array(3)"#, None, None, None, Some(r#"UNKNOWN_CONSTRUCTOR"#), Some(r#"INCOMPATIBLE_TYPE"#)),
    (5, true, r#"return new Array('x')"#, None, None, None, Some(r#"WRONG_ARGUMENT_TYPE"#), None),
    (5, true, r#"return new Array(2.5)"#, Some(r#"[null, null]"#), Some(2), None, None, Some(r#"DANGEROUS_CONVERSION"#)),
    // overload
    (5, false, r#"function h(integer a) { return 'i' } function h(big_integer a) { return 'b' } function k(c) { return h(c \ 1) } return [k(4), k(4L)]"#, Some(r#"["i", "b"]"#), Some(70), None, None, None),
    (5, false, r#"function h(integer a) { return 'i' } function h(real a) { return 'r' } function k(integer|real c) { return h(c) } return [k(4), k(4.5)]"#, Some(r#"["i", "r"]"#), Some(8), None, None, None),
    // boxed
    (4, false, r#"Array<Function<integer => integer>> t = [function(integer c) { return c }, function(integer c) { return c }] return [t[0](200) == t[1](200), t[0](5) == t[1](5), t[0](-128) == t[1](-128), t[0](-129) == t[1](-129), t[0](200) != t[1](200)]"#, Some(r#"[true, true, true, true, false]"#), Some(40), None, None, None),
    (4, true, r#"Array<Function<integer => integer>> t = [function(integer c) { return c }, function(integer c) { return c }] return [t[0](200) == t[1](200), t[0](5) == t[1](5), t[0](-128) == t[1](-128), t[0](-129) == t[1](-129), t[0](200) != t[1](200)]"#, Some(r#"[false, true, true, false, false]"#), Some(40), None, None, Some(r#"DANGEROUS_CONVERSION_VARIABLE"#)),
    (5, false, r#"Array<Function<integer => integer>> t = [function(integer c) { return c }, function(integer c) { return c }] return [t[0](200) == t[1](200), t[0](5) == t[1](5), t[0](-128) == t[1](-128), t[0](-129) == t[1](-129), t[0](200) != t[1](200)]"#, Some(r#"[true, true, true, true, false]"#), Some(40), None, None, None),
    (5, true, r#"Array<Function<integer => integer>> t = [function(integer c) { return c }, function(integer c) { return c }] return [t[0](200) == t[1](200), t[0](5) == t[1](5), t[0](-128) == t[1](-128), t[0](-129) == t[1](-129), t[0](200) != t[1](200)]"#, Some(r#"[true, true, true, true, false]"#), Some(40), None, None, Some(r#"DANGEROUS_CONVERSION_VARIABLE"#)),
];

#[test]
fn cases_0f6156d() {
    for &(version, strict, code, result, ops, error, compile_error, warning) in CASES {
        let options = RunOptions {
            version: Version::from_number(u32::from(version)).expect("version"),
            strict,
            ..RunOptions::default()
        };
        let out = run(code, &options);
        let first = |s: Severity| {
            out.diagnostics
                .iter()
                .find(|d| d.severity == s)
                .map(|d| d.code.name())
        };
        let what = format!("v{version}{} {code}", if strict { " strict" } else { "" });
        assert_eq!(
            first(Severity::Error),
            compile_error,
            "compile error of {what}"
        );
        assert_eq!(first(Severity::Warning), warning, "warning of {what}");
        if compile_error.is_some() {
            continue;
        }
        assert_eq!(out.result.as_deref(), result, "result of {what}");
        assert_eq!(
            out.error.as_ref().map(|e| e.code.name()),
            error,
            "error of {what}"
        );
        assert_eq!(Some(out.ops), ops, "operations of {what}");
    }
}

/// A linked list grown until `OUT_OF_MEMORY` (upstream TestRamCost, added with `0f6156d`'s
/// v5 RAM sampling) is released without overflowing the stack of a test thread.
#[test]
fn deep_list_released() {
    let options = RunOptions {
        version: Version::from_number(5).expect("version"),
        ..RunOptions::default()
    };
    let out = run(
        "class N { p } var h = null while (true) { var n = new N() n.p = h h = n }",
        &options,
    );
    assert_eq!(
        out.error.as_ref().map(|e| e.code.name()),
        Some("OUT_OF_MEMORY")
    );
}
