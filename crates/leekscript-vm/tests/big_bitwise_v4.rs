//! Bitwise operators on big integers in v4, checked against the Java oracle (2026-12-15):
//! an operator with a statically big operand (a literal, a typed variable, a big shift or
//! bitwise result) keeps every bit even when the other operand is untyped; two untyped
//! operands take the 64-bit form. v5 keeps the bits in every case.

use leekscript_syntax::Version;
use leekscript_vm::{RunOptions, run};

const CODE: &str = r#"
var p = 1L << 65
var n = 0L
var k = 65
var i = 0
big_integer tb = 1L << 65
big_integer tn = 0L
var arr = [1L << 65]
function f() { return 1L << 65 }
return [n | p, n | (1L << k), (1L << k) | n, n | (1L << 65), i | p, i | (1L << k), tn | tb,
	n | tb, tb | n, n | arr[0], n | f(), (0L | p) | n, n | (p + 0), n | (p * 1), n | -p, p >> 1,
	(1L << k) >> 1, tb >> 1, p << 1, n | 0L]
"#;

const B: &str = "36893488147419103232";
const H: &str = "18446744073709551616";

#[test]
fn v4_big_bitwise_follows_static_types() {
    let options = RunOptions {
        version: Version::from_number(4).expect("version"),
        ..RunOptions::default()
    };
    let out = run(CODE, &options);
    let want =
        format!("[0, {B}, {B}, {B}, 0, {B}, {B}, {B}, {B}, 0, 0, {B}, 0, 0, 0, 0, {H}, {H}, 0, 0]");
    assert_eq!(out.result.as_deref(), Some(want.as_str()));
}
