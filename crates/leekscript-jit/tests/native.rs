//! Targeted differential checks of what compiled code does natively or through a shortened
//! path (calls between compiled bodies, inlined library functions): each snippet runs through
//! the interpreter and the JIT for versions 2 to 5, and the outcomes must be identical —
//! result, error, operation count, RAM and log.

use leekscript_syntax::Version;
use leekscript_vm::{RunOptions, RunOutcome, run};

fn fingerprint(out: &RunOutcome) -> String {
    format!(
        "{:?}|{:?}|{}|{}|{:?}|{:?}",
        out.result,
        out.error,
        out.ops,
        out.ram,
        out.logs,
        out.diagnostics
            .iter()
            .map(|d| d.code.name())
            .collect::<Vec<_>>()
    )
}

const SNIPPETS: &[&str] = &[
    // Integer power: v2–4 round the exact power to a double (`7 ** 22`), v5 is exact.
    "function p(integer a, integer b) { return a ** b }
     return [p(7, 22), p(3, 39), p(5, 27), p(11, 18), p(-3, 39), p(2, 63), p(2, -1), p(0, -1), p(1, 4294967296)]",
    // Library functions inlined on numbers and arrays, and their other cases.
    "var r = [] for (var x in [0, -0.0, 3, -3, 2.5, -2.5, 1/0, -1/0, 0/0, -9223372036854775807 - 1, null, true, false, 'x', [1], [:]]) { push(r, abs(x)) } return r",
    "var xs = [0, -0.0, 0.0, 1, -1, 2.5, -2.5, 0/0, 1/0, -1/0, null, true, 'a', 7]
     var r = [] for (var a in xs) { for (var b in xs) { push(r, [min(a, b), max(a, b)]) } } return r",
    "var a = [1, 2, 3] var m = [1: 2] return [count(a), count([]), count(m), count(null), count('abc'), count(12), count([[1], [2]][1])]",
    "function f() { return [4, 5] } var s = 0 for (var i = 0; i < 10; i++) { s += count(f()) + abs(i - 5) + min(i, 3) + max(i, 7.5) } return s",
    "var x = 3 var y = -4.5 return [abs(x), abs(y), min(x, y), max(x, y), min(x, 2), max(y, -10)]",
    "var big = 12345678901234567890 return [abs(-big), min(big, 3), max(2, big)]",
    // Calls: arguments converted, defaults, extra arguments, recursion and its limit.
    "function fib(integer n) -> integer { return n < 2 ? n : fib(n - 1) + fib(n - 2) } return fib(15)",
    "function f(integer a, real b, c) { return [a, b, c] } return [f(1, 2, 3), f(1.7, 2, [1]), f('3', 4.5, null)]",
    "function f(a, b = a + 1, c = [a, b]) { return [a, b, c] } return [f(1), f(1, 5), f(1, 2, 3)]",
    "function f(a) { return a } return f(1, 2, [3])",
    "function f(@a) { push(a, 9) return a } var x = [1] var y = f(x) return [x, y]",
    "function f(n) { return n == 0 ? 0 : 1 + f(n - 1) } return f(150)",
    "function f(n) { return f(n + 1) } return f(0)",
    "function f(integer n) { var a = [n] var m = [n: a] var s = 'x' + n return [a, m, s] } var r = [] for (var i = 0; i < 20; i++) { push(r, f(i)) } return r",
    "function g(x) -> integer { return x } return [g(1), g(2.5)]",
    "function g(x) -> integer { return x } return g('a')",
    "function h(x) { var a = [x, x] var b = a return b } var r = [] for (var i = 0; i < 50; i++) { r = h(r) } return count(r)",
    "class A { x = 1 constructor(v) { this.x = v } m(a, b) { return this.x + a + b + n() } n() { return x * 2 } static s(a) { return a * 3 } }
     var a = new A(5) var t = 0 for (var i = 0; i < 20; i++) { t += a.m(i, 1) + A.s(i) } return t",
    "class A { f(integer a) { return a } } var a = new A() return [a.f(2), a.f(2.5)]",
    "class B { v = [] add(x) { push(v, x) return count(v) } } var b = new B() var r = 0 for (var i = 0; i < 30; i++) { r += b.add(i) } return [r, b.v]",
    // Field writes: typed, final, private, through `this` and implicit, replaced values.
    "class P { x = 0 integer n = 0 real r = 0.0 Array a = [] constructor(v) { x = v this.n = v } set(v) { x = v n = v r = v a = [v] return this.x } }
     var p = new P(1) var s = 0 for (var i = 0; i < 30; i++) { s += p.set(i) p.x = [i] p.n = i * 2 p.r = i / 2 } return [s, p.x, p.n, p.r, p.a]",
    "class P { integer n = 0 } var p = new P() p.n = 2.7 var a = p.n p.n = 'x' return [a, p.n]",
    "class P { final f = 1 g = 2 private h = 3 constructor() { f = 5 } setH(v) { h = v return h } } var p = new P() p.g = 4 p.f = 9 return [p.f, p.g, p.setH(7)]",
    "class P { private h = 3 } var p = new P() p.h = 8 return 1",
    "class P { v = null } var p = new P() var q = new P() for (var i = 0; i < 20; i++) { p.v = [i, [i]] q.v = p.v p.v = null } return [p.v, q.v]",
    "class A { x = 1 } class B extends A { y = 2 } var o = [new A(), new B(), new A()] for (var i = 0; i < 9; i++) { var e = o[i % 3] e.x = i } return [o[0].x, o[1].x, o[2].x]",
];

#[test]
fn jit_matches_interpreter_on_native_paths() {
    let mut failures = Vec::new();
    for version in [Version::V2, Version::V3, Version::V4, Version::V5] {
        for (i, code) in SNIPPETS.iter().enumerate() {
            for max_ops in [1_000_000_000, 3_000, 517] {
                let options = RunOptions {
                    version,
                    max_ops,
                    max_ram: 100_000,
                    ..RunOptions::default()
                };
                let a = run(code, &options);
                let b = leekscript_jit::run(code, &options);
                if fingerprint(&a) != fingerprint(&b) {
                    failures.push(format!(
                        "v{} snippet {i} max_ops {max_ops}:\n{code}\n--- interpreter\n{}\n--- jit\n{}\n",
                        version.number(),
                        fingerprint(&a),
                        fingerprint(&b)
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
