//! End to end: lsx programs compiled to v4 and v5, both outputs run in the VM.

use std::collections::{BTreeMap, HashMap};

use leekscript_lsx::{CompileOptions, Compiled, compile};
use leekscript_syntax::{ParseOptions, Version, parse, resolve_relative};
use leekscript_vm::{RunOptions, run};

fn build(files: &[(&str, &str)], options: &CompileOptions) -> Compiled {
    let map: HashMap<String, String> = files
        .iter()
        .map(|(n, t)| (n.to_string(), t.to_string()))
        .collect();
    compile(
        files[0].0,
        files[0].1,
        &mut |from: &str, path: &str| {
            let name = resolve_relative(from, path);
            map.get(&name).map(|t| (name, t.clone()))
        },
        options,
    )
}

/// Compiles, checks each output parses at its version without error and runs to `expected`.
fn runs_to(files: &[(&str, &str)], options: &CompileOptions, expected: &str) -> Compiled {
    let c = build(files, options);
    let errors: Vec<String> = c.errors.iter().map(|e| c.render(e)).collect();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(c.outputs.len(), options.targets.len());
    for out in &c.outputs {
        let p = parse(&out.text, &ParseOptions::new(out.version));
        assert!(
            p.is_ok(),
            "v{}: {:?}\n{}",
            out.version.number(),
            p.diagnostics,
            out.text
        );
        let r = run(
            &out.text,
            &RunOptions {
                version: out.version,
                ..RunOptions::default()
            },
        );
        assert!(
            r.compile_error().is_none(),
            "v{}: {:?}\n{}",
            out.version.number(),
            r.diagnostics,
            out.text
        );
        assert_eq!(
            r.result.as_deref(),
            Some(expected),
            "v{}: {:?}\n{}",
            out.version.number(),
            r.error,
            out.text
        );
    }
    c
}

#[test]
fn includes_are_bundled() {
    let c = runs_to(
        &[
            ("main.lsx", "include(\"lib/a.lsx\")\nreturn twice(21)"),
            (
                "lib/a.lsx",
                "include(\"b.lsx\")\nfunction twice(x) { return add(x, x) }",
            ),
            ("lib/b.lsx", "function add(a, b) { return a + b }"),
        ],
        // Not optimised: `add` would be inlined, then removed.
        &CompileOptions {
            optimize: false,
            ..CompileOptions::default()
        },
        "42",
    );
    assert!(!c.outputs[0].text.contains("include"));
    // Source map: the `return` of main.lsx and the function of lib/b.lsx.
    let lines = &c.outputs[0].lines;
    assert!(lines.contains(&(0, 2, 0)), "{lines:?}");
    assert!(c.source_map_json(&c.outputs[1]).starts_with(
        "{\"version\":1,\"target\":5,\"files\":[\"main.lsx\",\"lib/a.lsx\",\"lib/b.lsx\"]"
    ));
}

#[test]
fn v5_syntax_lowered_for_v4() {
    let src = r#"
function first<T>(Array<T> a) -> T { return a[0] }
function isInt(x) -> x is integer { return x instanceof Integer }
var total = 0
for [1, 2, 3] { total += it }
{
    var scoped = 10
    total += scoped
}
var k = 2
var name = match (k) { 1 => "one", 2, 3 => "few", _ => "many" }
return "${name}:${total}:${first([7])}:${isInt(3)}"
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "\"few:16:7:true\"",
    );
    let v4 = &c.outputs[0].text;
    assert!(
        !v4.contains("match") && !v4.contains("${") && !v4.contains("<T>"),
        "{v4}"
    );
}

#[test]
fn defines_and_cfg() {
    let src = r#"
@define global DEBUG = false
@define global LEVEL = 2
@cfg("trace") function trace(x) { debug(x) }
var r = 0
if (DEBUG) { r = 100 } else if (LEVEL == 2) { r += 2 } else { r += 3 }
if (DEBUG && r > 0) { trace(r) }
return r + (DEBUG ? 1000 : 0)
"#;
    let c = runs_to(&[("main.lsx", src)], &CompileOptions::default(), "2");
    let text = &c.outputs[0].text;
    assert!(
        !text.contains("DEBUG") && !text.contains("trace") && !text.contains("100"),
        "{text}"
    );
    // Overridden: DEBUG on, the trace feature built.
    let options = CompileOptions {
        defines: BTreeMap::from([("DEBUG".to_string(), "true".to_string())]),
        features: vec!["trace".into()],
        ..CompileOptions::default()
    };
    runs_to(&[("main.lsx", src)], &options, "1100");
}

#[test]
fn errors_are_located() {
    let c = build(
        &[("main.lsx", "@define global X = 1\nX = 2\nreturn X")],
        &CompileOptions::default(),
    );
    assert!(c.outputs.is_empty());
    assert_eq!(
        c.render(&c.errors[0]),
        "main.lsx:2:1: @define X cannot be assigned"
    );
    let c = build(
        &[(
            "main.lsx",
            "var v = match (f()) { _ => 1 }\nfunction f() { return 1 }",
        )],
        &CompileOptions {
            targets: vec![Version::V4],
            ..CompileOptions::default()
        },
    );
    assert!(
        c.errors[0].message.starts_with("match on a computed value"),
        "{:?}",
        c.errors
    );
}

#[test]
fn comptime_tables() {
    let src = r#"
@comptime function squares(n) {
    var a = []
    for (var i = 0; i < n; i++) { push(a, i * i) }
    return a
}
function half(x) { return x / 2 }
@comptime global SQ = squares(6)
@comptime global N = count(SQ)
@comptime global NAMES = ["a": 'it\'s', "b": "x\"y", "c": half(3)]
@comptime global BIG = 1L << 70
@comptime global S = <3, 1>
return [SQ[5], N, NAMES["a"], NAMES["b"], NAMES["c"], BIG == 1L << 70, 3 in S, 2 in S]
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        r#"[25, 6, "it\'s", "x"y", 1.5, true, true, false]"#,
    );
    let v4 = &c.outputs[0].text;
    assert!(
        v4.starts_with("class Lsx {\n\tstatic final SQ = [0, 1, 4, 9, 16, 25];"),
        "{v4}"
    );
    assert!(
        !v4.contains("squares") && v4.contains("return [Lsx.SQ[5], 6,"),
        "{v4}"
    );
}

#[test]
fn comptime_errors() {
    let c = build(
        &[("main.lsx", "@comptime global X = getCell()\nreturn X")],
        &CompileOptions::default(),
    );
    assert!(
        c.errors[0]
            .message
            .starts_with("@comptime evaluation failed"),
        "{:?}",
        c.errors
    );
}

#[test]
fn inline_functions() {
    let src = r#"
@define global W = 35
@inline function x(c) { return c % W }
@inline function y(c) { return c \ W }
@inline function dist(a, b) { return abs(x(a) - x(b)) + abs(y(a) - y(b)) }
@inline function twice(v) { return v + v }
function f() { return 3 }
var n = 0
var t = twice(f())
var u = dist(36, 72)
var keep = twice
return [u, t, keep(2)]
"#;
    // Without the optimiser, which would inline `twice` and `f` too.
    let options = CompileOptions {
        optimize: false,
        ..CompileOptions::default()
    };
    let c = runs_to(&[("main.lsx", src)], &options, "[2, 6, 4]");
    let v4 = &c.outputs[0].text;
    // dist and x/y inlined and removed; twice kept (used as a value, and its call with a
    // complex argument used twice stays a call).
    assert!(
        !v4.contains("function dist") && !v4.contains("function x"),
        "{v4}"
    );
    assert!(
        v4.contains("function twice") && v4.contains("var t = twice(f());"),
        "{v4}"
    );
    assert!(
        v4.contains("var u = abs(36 % 35 - 72 % 35) + abs(36 \\ 35 - 72 \\ 35);"),
        "{v4}"
    );
}

#[test]
fn inline_saves_operations() {
    let body = "var s = 0\nfor (var i = 0; i < 1000; i++) { s += sq(i) }\nreturn s";
    let plain = format!("function sq(v) {{ return v * v }}\n{body}");
    let inlined = format!("@inline function sq(v) {{ return v * v }}\n{body}");
    let ops = |src: &str| {
        let c = runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                targets: vec![Version::V4],
                optimize: false,
                ..CompileOptions::default()
            },
            "332833500",
        );
        run(&c.outputs[0].text, &RunOptions::default()).ops
    };
    assert_eq!(ops(&plain) - ops(&inlined), 1000);
}

#[test]
fn optimizer_inlines_getters() {
    let src = r#"
class P {
    integer x
    constructor(integer x) { this.x = x }
    integer getX() { return x }
    real half() { return x / 2 }
}
function sum(a, b) { return a + b }
P p = new P(7)
integer s = 0
for (integer i = 0; i < 100; i++) {
    if (p != null) s = s + sum(p.getX(), i)
}
return [s, p.half()]
"#;
    let ops = |optimize: bool| {
        let c = runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                optimize,
                ..CompileOptions::default()
            },
            "[5650, 3.5]",
        );
        (
            run(&c.outputs[0].text, &RunOptions::default()).ops,
            c.outputs[0].text.clone(),
        )
    };
    let ((plain, _), (fast, text)) = (ops(false), ops(true));
    // Per iteration: sum() 1, getX() 1, `!= null` 1, `s = s +` 1; half(): call 1, `/ 2` 3;
    // and P, immutable and never compared, is an automatic value class: no object (`new`, and
    // the field reads, 4).
    assert_eq!(plain - fast, 400 + 1 + 3 + 4, "{text}");
    assert!(text.contains("s += p + i;"), "{text}");
}

#[test]
fn clones_through_field_initialisers() {
    let src = r#"
class E { integer v = 5 }
class U {
    integer id = 0
    integer life = 100
    real x = 1.5
    a = 1 b = 2 c = 3 d = 4 e = 5 f = 6
    string name = "u"
    Array<integer> arr = [1, 2]
    E ef = new E()
    integer noInit
    constructor(integer id) { this.id = id; noInit = 7 }
    U copy() { return clone(this) }
}
U u = new U(3)
u.arr[0] = 9
u.life = 42
var c1 = u.copy()
U src = u
var c2 = clone(src)
var nothing = null
var c3 = clone(nothing)
var fresh = new U(4)
return [c1.id, c1.life, c1.x, c1.name, c1.noInit, c1.arr === u.arr, c1.ef === u.ef, c1 !== u,
    c2.life, c2.noInit, c3, fresh.life, fresh.arr, fresh.arr !== u.arr, fresh.noInit, string(c1) == string(u)]
"#;
    let expected =
        "[3, 42, 1.5, \"u\", 7, true, true, true, 42, 7, null, 100, [1, 2], true, 7, true]";
    for version in [Version::V4, Version::V5] {
        let ops = |optimize: bool| {
            let c = runs_to(
                &[("main.lsx", src)],
                &CompileOptions {
                    optimize,
                    targets: vec![version],
                    ..CompileOptions::default()
                },
                expected,
            );
            let o = &c.outputs[0];
            (
                run(
                    &o.text,
                    &RunOptions {
                        version,
                        ..RunOptions::default()
                    },
                )
                .ops,
                o.text.clone(),
                o.stats.copies,
            )
        };
        let ((plain, _, _), (fast, text, copies)) = (ops(false), ops(true));
        assert_eq!(copies, 2, "{text}");
        assert!(
            text.contains("__lsxCopy(this)") && text.contains("U.__lsxCopyN(src)"),
            "{text}"
        );
        // 13 fields: clone 14 each; copy 5 + 3 (one field without initialiser), +1 call and
        // +2 null test outside: 6 + 3 saved (one more in v5, where the clone of the typed
        // `src` costs one more). Normal constructions cost the same. Both counts agree with
        // the Java generator.
        let saved = if version == Version::V5 { 10 } else { 9 };
        assert_eq!(plain - fast, saved, "v{}\n{text}", version.number());
    }
}

#[test]
fn field_reads_hoisted_out_of_loops() {
    let src = r#"
class N { integer v = 1 }
class S {
    integer n = 50
    Array<integer> data = []
    real scale = 2.0
    integer counter = 0
    N none
    constructor() { for (var i = 0; i < 50; i++) push(data, i) }
    real sum() {
        real s = 0
        for (var i = 0; i < n; i++) s += data[i] * scale
        return s
    }
    integer bump() {
        // n is read in the condition, counter written: counter stays a field read.
        for (var i = 0; i < n; i++) counter += 1
        return counter
    }
    void grow() { scale = scale * 1.0 }
    real withCalls() {
        // scale is written outside constructors (grow) and the loop calls user code.
        real s = 0
        for (var i = 0; i < n; i++) { grow(); s += scale + data[i] }
        return s
    }
    integer lambdas() {
        var fs = []
        for (var i = 0; i < 3; i++) push(fs, () => n + data[i])
        n = 10
        return fs[2]()
    }
    integer nulls() {
        var k = 0
        for (var i = 0; i < 3; i++) if (none == null && none == null) k++
        return k
    }
}
var s = new S()
return [s.sum(), s.bump(), s.withCalls(), s.nulls(), s.lambdas()]
"#;
    let expected = "[2450.0, 50, 1325.0, 3, 13]";
    for version in [Version::V4, Version::V5] {
        let ops = |optimize: bool| {
            let c = runs_to(
                &[("main.lsx", src)],
                &CompileOptions {
                    optimize,
                    targets: vec![version],
                    ..CompileOptions::default()
                },
                expected,
            );
            let o = &c.outputs[0];
            (
                run(
                    &o.text,
                    &RunOptions {
                        version,
                        ..RunOptions::default()
                    },
                )
                .ops,
                o.text.clone(),
                o.stats.hoisted,
            )
        };
        let ((plain, _, _), (fast, text, hoisted)) = (ops(false), ops(true));
        assert!(
            !text.contains("this.counter;") && text.contains("s += scale + "),
            "{text}"
        );
        assert!(hoisted >= 3, "{hoisted}\n{text}");
        assert!(
            plain - fast > 150,
            "v{}: {plain} → {fast}\n{text}",
            version.number()
        );
    }
}

#[test]
fn hoisting_sees_constructors_writing_other_objects() {
    let src = r#"
class P {
    integer v = 0
    constructor(Q q) { q.v = q.v + 1 }
}
class Q {
    integer v = 0
    integer run() {
        integer s = 0
        for (var i = 0; i < 4; i++) { new P(this); s += v + v }
        return s
    }
}
return new Q().run()
"#;
    for version in [Version::V4, Version::V5] {
        let c = runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                targets: vec![version],
                ..CompileOptions::default()
            },
            "20",
        );
        assert!(
            !c.outputs[0].text.contains("__lsxF"),
            "{}",
            c.outputs[0].text
        );
    }
}

#[test]
fn enums_lowered_for_v4() {
    // Results from the Java generator on the v5 source (2026-12-15); the v4 output matches it
    // there too, with fewer operations.
    let src = r#"
enum Color { RED, GREEN = 5, BLUE;
    string label() { return this.name() + "!" }
    boolean warm() { return this == Color.RED }
    static Color pick(integer i) { return i > 0 ? Color.BLUE : Color.RED }
}
enum Dir { UP = "u", DOWN = "d" }
Color c = Color.GREEN
var r = []
push(r, c.name())
push(r, c.ordinal())
push(r, c.value())
push(r, c.label())
push(r, Color.BLUE.warm())
push(r, Color.RED.warm())
push(r, Color.values())
push(r, Color.fromValue(6))
push(r, Color.fromValue(7))
push(r, Color.fromName("RED"))
push(r, Color.fromName("NOPE"))
push(r, Color.nameOf(5))
push(r, Color.nameOf(4))
push(r, Color.pick(1))
push(r, Dir.DOWN)
push(r, Dir.values())
Dir d = Dir.UP
push(r, d.name())
push(r, d.ordinal())
push(r, 5 instanceof Color)
push(r, 4 instanceof Color)
push(r, match (c) { Color.RED -> "r" Color.GREEN -> "g" Color.BLUE -> "b" })
var m = [:]
m[Color.BLUE] = "blue"
push(r, m)
Color? n = Color.fromValue(c + 1)
push(r, n)
return r
"#;
    let expected = r#"["GREEN", 1, 5, "GREEN!", false, true, [0, 5, 6], 6, null, 0, null, "GREEN", null, 6, "d", ["u", "d"], "UP", 0, true, false, "g", [6 : "blue"], 6]"#;
    let original = run(
        &src.replace("push(", "Array.push("),
        &RunOptions {
            version: Version::V5,
            ..RunOptions::default()
        },
    );
    assert_eq!(original.result.as_deref(), Some(expected));
    for optimize in [false, true] {
        let c = runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                optimize,
                ..CompileOptions::default()
            },
            expected,
        );
        let v4 = c.outputs.iter().find(|o| o.version == Version::V4).unwrap();
        assert!(!v4.text.contains("enum "), "{}", v4.text);
        let ops = run(
            &v4.text,
            &RunOptions {
                version: Version::V4,
                ..RunOptions::default()
            },
        )
        .ops;
        assert!(ops < original.ops, "{ops} ≥ {}", original.ops);
    }
}

#[test]
fn constructor_assignments_become_initialisers() {
    let src = r#"
global LOG = []
global integer K = 3
function note(x) { push(LOG, x) return x }
class Q {
    integer a
    integer b
    real c = 1.5
    Array<integer> arr = []
    string s = "q"
    integer d = 9
    constructor(integer x, Array<integer> xs) {
        a = x
        this.b = x * K + 1
        arr = xs
        s = "q" + x
    }
    Q copy() { return clone(this) }
    Q twin() { return new Q(a + 1, arr) }
}
class P {
    integer a
    integer b
    integer c
    constructor(integer x, integer y) {
        a = x
        b = y
        c = x + y
        note(a + b)
    }
}
class R {
    a = 0 b = 0 c = 0
    constructor(x) { a = x b = x c = x }
}
class S {
    a = note(100)
    b = 0 c = 0 d = 0
    constructor(x) { b = x c = x d = x }
}
var ks = [R]
var qs = []
for (var i = 0; i < 20; i++) push(qs, new Q(i, [i, i + 1]))
var q = qs[5]
var q2 = q.copy()
q2.a = 77
var t = q.twin()
var p = new P(2, 3)
var r = new ks[0](4)
var s = new S(6)
return [q.a, q.b, q.c, q.arr, q.s, q.d, q2.a, q2.b, q2.s, q.a, t.a, t.arr === q.arr, p.a, p.b, p.c, r.c, s.a, s.d, LOG, qs[19].b]
"#;
    let expected = r#"[5, 16, 1.5, [5, 6], "q5", 9, 77, 16, "q5", 5, 6, true, 2, 3, 5, 4, 100, 6, [5, 100], 58]"#;
    for version in [Version::V4, Version::V5] {
        let build_ops = |optimize: bool| {
            let c = runs_to(
                &[("main.lsx", src)],
                &CompileOptions {
                    optimize,
                    targets: vec![version],
                    ..CompileOptions::default()
                },
                expected,
            );
            let o = &c.outputs[0];
            let ops = run(
                &o.text,
                &RunOptions {
                    version,
                    ..RunOptions::default()
                },
            )
            .ops;
            (ops, o.text.clone(), o.stats.constructors)
        };
        let ((plain, _, _), (fast, text, n)) = (build_ops(false), build_ops(true));
        // Q only: P saves too little, R is used as a value, S's initialiser calls user code.
        assert_eq!(n, 1, "{text}");
        assert!(
            text.contains("Q.__lsxMake(i, [i, i + 1])") && text.contains("__lsxMake(a + 1, arr)"),
            "{text}"
        );
        assert!(
            text.contains("new R(")
                || text.contains("new ks[0](4)")
                || text.contains("new ks_0(4)"),
            "{text}"
        );
        // 21 constructions of Q with 4 assignments: 8 − 3 each.
        assert!(
            plain - fast >= 21 * 5,
            "v{}: {plain} → {fast}\n{text}",
            version.number()
        );
    }
}

#[test]
fn derived_methods() {
    let src = r#"
@record
class Pos {
    integer x
    integer y
    boolean up = false
}
class Unit {
    integer id
    integer? cell = null
    real life = 1.5
    string name = "u"
    constructor(integer i) { id = i }
}
class Hero extends Unit {
    integer lvl = 3
    constructor(integer i) { super(i) }
}
var a = new Pos(1, 2)
var b = new Pos(1, 2)
var c = new Pos(2, 0)
Unit u = new Unit(4)
Unit v = u.copy()
v.life = 9.0
Hero h = new Hero(5)
Hero h2 = h.copy()
var sorted = [c, b, a]
sort(sorted, (p, q) => p.compare(q))
return [a.equals(b), a.equals(c), a.hash() == b.hash(), a.hash() == c.hash(), a.compare(c), c.compare(a), a.compare(b),
    string(a), u.equals(v), u.life, v.life, string(u), h.equals(h2), h2 instanceof Hero, string(h2), u.equals(h), a.equals(null), sorted[0].x, u.string()]
"#;
    let expected = r#"[true, false, true, false, -1, 1, 0, "Pos {x: 1, y: 2, up: false}", false, 1.5, 9.0, "Unit {id: 4, cell: null, life: 1.5, name: "u"}", true, true, "Hero {id: 5, cell: null, life: 1.5, name: "u", lvl: 3}", false, false, 2, "Unit {id: 4, cell: null, life: 1.5, name: "u"}"]"#;
    for optimize in [false, true] {
        runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                optimize,
                ..CompileOptions::default()
            },
            expected,
        );
    }
    // Asked for, impossible: an error at the class.
    let c = build(
        &[(
            "main.lsx",
            "@derive(\"hash\")\nclass R { real r = 1.0 }\nreturn 0\n",
        )],
        &CompileOptions::default(),
    );
    let errors: Vec<String> = c.errors.iter().map(|e| c.render(e)).collect();
    assert!(
        errors.len() == 1
            && errors[0].contains("cannot derive R.hash(): field r is not integer or boolean"),
        "{errors:?}"
    );
}

#[test]
fn memoised_functions() {
    let src = r#"
global CALLS = 0
global NULLS = 0
@memo
function fib(n) {
    CALLS++
    if (n < 2) return n
    return fib(n - 1) + fib(n - 2)
}
@memo("fight")
function sq(x) {
    CALLS++
    var f = function(y) { return y * 2 }
    return f(x) * x / 2
}
@memo
function none(x) { NULLS++ return null }
class M {
    @memo
    static integer add(integer a, integer b) { CALLS++ return a + b }
}
var before = CALLS
var r = [fib(40), M.add(2, 3), M.add(2, 3), M.add(3, 2), sq(7), sq(7), none(1), none(1)]
return [r, CALLS - before, NULLS]
"#;
    use leekscript_vm::{
        Ai, AiOptions, CompileOptions as VmOptions, NoHost, compile as vm_compile,
    };
    // Turn 1: fib(40) in 41 calls, add twice, sq once. Turn 2: the per-turn caches are empty
    // again (fib 41, add 2), sq's fight cache still holds 7.
    let turn1 = "[[102334155, 5, 5, 5, 49.0, 49.0, null, null], 44, 2]";
    let turn2 = "[[102334155, 5, 5, 5, 49.0, 49.0, null, null], 43, 4]";
    for optimize in [false, true] {
        let c = runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                optimize,
                ..CompileOptions::default()
            },
            turn1,
        );
        for o in &c.outputs {
            let compiled = vm_compile(
                &o.text,
                &VmOptions {
                    version: o.version,
                    strict: false,
                    manifest: None,
                    name: "memo",
                },
            );
            let mut ai = Ai::new(&compiled, &AiOptions::default()).unwrap();
            ai.init(&mut NoHost).unwrap();
            let mut results = Vec::new();
            for _ in 0..2 {
                let t = ai.run_turn(&mut NoHost, 10_000_000);
                assert!(t.error.is_none(), "{:?}", t.error);
                let r = ai.with_runtime(&mut NoHost, |h| {
                    leekscript_runtime::render::export(h, &t.result)
                });
                results.push(r.unwrap().to_string_lossy().to_string());
            }
            assert_eq!(results, [turn1, turn2], "v{}", o.version.number());
        }
    }
    // A parameter assigned in the body: an error.
    let c = build(
        &[(
            "main.lsx",
            "@memo\nfunction f(n) { n++ return n }\nreturn f(1)\n",
        )],
        &CompileOptions::default(),
    );
    let errors: Vec<String> = c.errors.iter().map(|e| c.render(e)).collect();
    assert!(
        errors.len() == 1 && errors[0].contains("parameter n is assigned"),
        "{errors:?}"
    );
}

#[test]
fn functions_specialised_for_literal_arguments() {
    // The functions read a run-time global: not evaluated at build time (autocomptime).
    let src = r#"
global Z = 0
Z = 0
function score(mode, x) {
    if (mode == 0) return x * 2 + Z
    else if (mode == 1) return x + 100
    return mode > 1 ? -x : x
}
function walk(integer n, boolean deep) {
    if (n <= Z) return 0
    return (deep ? 2 : 1) + walk(n - 1, deep)
}
function plain(a, b) { return a + b + Z }
function typed(integer k, x) { return k == 1 ? x : Z }
function bumped(k, x) { k++ return k == 1 ? x : -x + Z }
var s = 0
for (var i = 0; i < 100; i++) {
    s += score(0, i) + score(1, i) + score(2, i)
}
return [s, walk(30, true), walk(30, false), plain(1, 2), typed("1", 5), bumped(0, 5), score(3, 4)]
"#;
    let expected = "[19900, 60, 30, 3, 5, 5, -4]";
    for version in [Version::V4, Version::V5] {
        let build_ops = |optimize: bool| {
            let c = runs_to(
                &[("main.lsx", src)],
                &CompileOptions {
                    optimize,
                    targets: vec![version],
                    ..CompileOptions::default()
                },
                expected,
            );
            let o = &c.outputs[0];
            (
                run(
                    &o.text,
                    &RunOptions {
                        version,
                        ..RunOptions::default()
                    },
                )
                .ops,
                o.text.clone(),
            )
        };
        let ((plain, _), (fast, text)) = (build_ops(false), build_ops(true));
        // typed("1", …) (no conversion skipped) and bumped (k assigned) stay calls.
        assert!(
            text.contains("typed(\"1\", 5)") && text.contains("bumped(0, 5)"),
            "{text}"
        );
        assert!(
            !text.contains("score__lsxS"),
            "inlined copies removed\n{text}"
        );
        assert!(
            fast * 2 < plain,
            "v{}: {plain} → {fast}\n{text}",
            version.number()
        );
    }
}

#[test]
fn field_reads_of_locals_hoisted_out_of_loops() {
    let src = r#"
class V { integer x = 1 integer y = 2 integer w = 0 V? next = null }
function grow(V v) { v.w = v.w + 1 }
function sum(V a, integer n) {
    var s = 0
    for (var i = 0; i < n; i++) s += a.x * i + a.y
    return s
}
function guarded(V? a) {
    var s = 0
    for (var i = 0; i < 5; i++) { if (a != null) s += a.x + a.x }
    return s
}
function moving(V a) {
    var s = 0
    var p = a
    for (var i = 0; i < 3; i++) { s += p.x + p.x p = p.next ?? a }
    return s
}
function written(V a) {
    var s = 0
    for (var i = 0; i < 4; i++) { s += a.w + a.w a.w = i }
    return s
}
function called(V a) {
    var s = 0
    for (var i = 0; i < 4; i++) { s += a.w + a.w grow(a) }
    return s
}
function captured(V a, V b) {
    var s = 0
    var swap = function() { a = b }
    for (var i = 0; i < 3; i++) { s += a.x + a.x swap() }
    return s
}
var vs = [new V(), new V()]
var t = 0
for (V v in vs) { t += v.x + v.y + v.x }
var b = new V()
b.x = 10
return [sum(new V(), 100), guarded(null), guarded(b), moving(b), written(new V()), called(new V()), captured(new V(), b), t]
"#;
    let expected = "[5150, 0, 100, 60, 6, 12, 42, 8]";
    for version in [Version::V4, Version::V5] {
        let build_ops = |optimize: bool| {
            let c = runs_to(
                &[("main.lsx", src)],
                &CompileOptions {
                    optimize,
                    targets: vec![version],
                    ..CompileOptions::default()
                },
                expected,
            );
            let o = &c.outputs[0];
            (
                run(
                    &o.text,
                    &RunOptions {
                        version,
                        ..RunOptions::default()
                    },
                )
                .ops,
                o.text.clone(),
            )
        };
        let ((plain, _), (fast, text)) = (build_ops(false), build_ops(true));
        // sum: a.x, a.y (null-safe reads). Not: guarded's a.x (read under a condition), p
        // (reassigned), a.w (written, or written by a call), a (captured, reassigned by a
        // closure called), v (loop variable).
        assert_eq!(text.matches("?.").count(), 2, "{text}");
        assert!(
            plain - fast > 200,
            "v{}: {plain} → {fast}\n{text}",
            version.number()
        );
    }
}

#[test]
fn static_methods_specialised_for_literal_arguments() {
    let src = r#"
class Geo {
    static integer dist(integer a, integer b, boolean manhattan) {
        if (manhattan) return abs(a - b) * 2
        return a > b ? a - b : b - a
    }
    static integer twice(integer a, boolean manhattan) { return dist(a, 1, manhattan) + dist(a, 2, true) }
    static integer shadowed(integer dist) { return dist + 1 }
}
class Sub extends Geo {
    static integer run() { return dist(1, 2, true) }
}
var t = 0
for (var i = 0; i < 50; i++) t += Geo.dist(i, 7, false) + Geo.dist(i, 2, true)
return [t, Geo.twice(5, false), Sub.run(), Geo.shadowed(4)]
"#;
    let expected = "[3193, 10, 2, 5]";
    for version in [Version::V4, Version::V5] {
        let build = |optimize: bool| {
            let c = runs_to(
                &[("main.lsx", src)],
                &CompileOptions {
                    optimize,
                    targets: vec![version],
                    ..CompileOptions::default()
                },
                expected,
            );
            let o = &c.outputs[0];
            (
                run(
                    &o.text,
                    &RunOptions {
                        version,
                        ..RunOptions::default()
                    },
                )
                .ops,
                o.text.clone(),
            )
        };
        let ((plain, _), (fast, text)) = (build(false), build(true));
        // Calls from outside (`Geo.dist(i, 7, false)`) and implicit ones inside the class
        // (`dist(a, 2, true)`); not the inherited implicit call of Sub (resolved by name).
        assert!(text.contains("Geo.dist__lsxS2(i, 7)"), "{text}");
        assert!(text.contains("+ dist__lsxS1(a, 2)"), "{text}");
        assert!(text.contains("return dist(1, 2, true)"), "{text}");
        assert!(
            fast < plain,
            "v{}: {plain} → {fast}\n{text}",
            version.number()
        );
    }
}

#[test]
fn values_cached_in_statement_runs_and_counts_out_of_loops() {
    let src = r#"
class V { integer x = 1 integer y = 2 }
function grow(Array<integer> a) { push(a, 1) }
function zeroes(Array<integer> a) { var z = 0 for (var i = 0; i < count(a); i++) { if (a[i] == 0) z++ a[i] = 0 } return z }
function drain(Array<integer> a) { var n = 0 while (count(a) > 0) { pop(a) n++ } return n }
function drainAlias(Array<integer> a) { var b = a var n = 0 while (count(a) > 1) { b += [] remove(b, 0) n++ } return n }
function growing(Array<integer> a) { var n = 0 for (var i = 0; i < count(a) && i < 5; i++) { grow(a) n++ } return n }
function score(V v, Array<integer> a, integer i) {
    var s = v.x + v.y * v.x + a[i]
    s += a[i] * a[i] + v.x
    return s
}
function guardedRead(Array<integer> a, integer i) {
    var s = 0
    if (i < count(a)) s = a[i] + a[i] + a[i]
    return s
}
function lateRead(Array<integer> a, integer i, boolean c) {
    var s = 0
    if (c) s = a[i]
    return s + a[i] + a[i]
}
function maybe(Array<integer> a, integer i) {
    if (i >= count(a)) return -1
    return a[i] + a[i] * a[i]
}
function maps(Map<string, integer> m) { return m["a"] + m["a"] * 2 }
function swapped(V v, V w) {
    var s = v.x + v.x
    v = w
    w.x = 5
    return s + v.x + v.x + v.x
}
var b = [1, 2, 3]
return [zeroes([3, 0, 5, 0]), drain([1, 2, 3]), drainAlias([1, 2, 3, 4]), growing([1]), score(new V(), [4, 5], 1),
    guardedRead(b, 7), guardedRead(b, 2), lateRead(b, 1, false), maybe(b, 9), maybe(b, 1), maps(["a": 3]), swapped(new V(), new V())]
"#;
    let expected = "[2, 3, 3, 5, 34, 0, 9, 4, -1, 6, 9, 17]";
    for version in [Version::V4, Version::V5] {
        let build = |optimize: bool| {
            let c = runs_to(
                &[("main.lsx", src)],
                &CompileOptions {
                    optimize,
                    strict: true,
                    targets: vec![version],
                    ..CompileOptions::default()
                },
                expected,
            );
            let o = &c.outputs[0];
            let r = run(
                &o.text,
                &RunOptions {
                    version,
                    ..RunOptions::default()
                },
            );
            (r, o.text.clone())
        };
        let ((plain, _), (fast, text)) = (build(false), build(true));
        // Cached: count(a) of zeroes (array writes do not resize), v.x and a[i] of score,
        // a[i] in guardedRead's branch and after maybe's early return, m["a"], swapped's v.x
        // after v is reassigned and w.x written (a new run). Not: the resizing loops,
        // lateRead's a[i] (first read conditional: out of bounds fails), swapped's first v.x
        // reads (two).
        // (the cached values' locals named after them)
        for d in [
            "var count_a = ",
            "count(a);",
            "var v_x = v?.x;",
            "var m_a = m[\"a\"];",
        ] {
            assert!(text.contains(d), "{d}\n{text}");
        }
        assert_eq!(text.matches("count_a = ").count(), 1, "{text}");
        assert_eq!(text.matches("var a_i = a[i];").count(), 3, "{text}");
        assert_eq!(text.matches(" = v?.x;").count(), 2, "{text}");
        assert!(
            fast.ops < plain.ops,
            "v{}: {} → {}",
            version.number(),
            plain.ops,
            fast.ops
        );
    }
}

#[test]
fn v5_namespace_calls_lowered_for_v4() {
    let src = r#"
var a = [3, 1]
Array.push(a, 2)
var s = Math.sqrt(16) + Number.abs(-2)
return [a, s, Array.count(a), String.length("abc"), Math.max(2, 9)]
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[[3, 1, 2], 6.0, 3, 3, 9]",
    );
    let v4 = &c
        .outputs
        .iter()
        .find(|o| o.version == Version::V4)
        .unwrap()
        .text;
    assert!(
        v4.contains("push(a, 2);") && v4.contains("sqrt(16) + abs(-2)"),
        "{v4}"
    );
    // A v5-only namespace function has no v4 form.
    let c = build(
        &[("main.lsx", "return Set.sum(<1, 2>)")],
        &CompileOptions {
            targets: vec![Version::V4],
            ..CompileOptions::default()
        },
    );
    let errors: Vec<String> = c.errors.iter().map(|e| c.render(e)).collect();
    assert!(
        errors
            .iter()
            .any(|e| e.contains("Set.sum has no LeekScript 4 form")),
        "{errors:?}"
    );
}

#[test]
fn constants_propagated_and_folded() {
    let src = r#"
global n = 100
class K {
    static final W = 12
    static final NAME = "k"
    static final R = 0.5
    private static final P = 3
    static lin(x) { return x * W + R + P }
    static shadow(W) { return W * 2 }
}
function f(a) {
    var n2 = 7
    var m = 3
    m += a
    real r = 2.0
    var s = "x" + n2 + K.NAME
    var out = [n2 * 2 + 1, m, r * 4, s, n, 1 << 8, ~0xFF00, 7 / 2, 7 \ 2, -7 % 3, K.W * K.W, K.lin(2), K.shadow(5)]
    if (true) {
        var inner = 5
        push(out, inner * inner)
    }
    var l = (x) => x + n2
    push(out, l(1))
    var k = 1
    var map = [k: 2]
    push(out, map)
    return out
}
return f(1)
"#;
    let expected =
        "[15, 4, 8.0, \"x7k\", 100, 256, -65281, 3.5, 3, -1, 144, 27.5, 10, 25, 8, [1 : 2]]";
    let c = runs_to(&[("main.lsx", src)], &CompileOptions::default(), expected);
    for o in &c.outputs {
        let t = &o.text;
        assert!(o.stats.folded > 0, "{t}");
        // Locals, statics (bare in their class, qualified elsewhere) and arithmetic.
        for folded in [
            "x * 12 + 0.5 + 3",
            "'x7k'",
            // `n`, a global never assigned, is evaluated at build time (autocomptime).
            "[15, m, 8.0, s, Lsx.n, 256, -65281, 3.5, 3, -1, 144",
            "push(out, 25)",
            "(x + 7)",
        ] {
            assert!(t.contains(folded), "{folded}\n{t}");
        }
        // Map keys and arguments keep the variable. `shadow` (its parameter
        // hides the static) was inlined, then removed.
        assert!(t.contains("[k : 2]") || t.contains("[k: 2]"), "{t}");
        assert!(!t.contains("shadow"), "{t}");
        assert!(!t.contains("var inner") && !t.contains("var n2"), "{t}");
    }
}

#[test]
fn integer_products_by_powers_of_two_become_shifts() {
    let src = r#"
function f(integer a, b, real r) {
    integer z = a * 8
    z *= 4
    var w = 16 * a
    var u = b * 4
    var q = r * 2
    var big = a * 4611686018427387904
    return [z, w, u, q, big]
}
return [f(5, 2, 1.5), f(-3, 2.5, 0.25)]
"#;
    let expected =
        "[[160, 80, 8, 3.0, 4611686018427387904], [-96, -48, 10.0, 0.5, 4611686018427387904]]";
    for strict in [false, true] {
        let c = runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                strict,
                ..CompileOptions::default()
            },
            expected,
        );
        for o in &c.outputs {
            let t = &o.text;
            assert_eq!(o.stats.shifts, 4, "{t}");
            for s in ["a << 3", "z <<= 2", "a << 4", "b * 4", "r * 2", "a << 62"] {
                assert!(t.contains(s), "{s}\n{t}");
            }
        }
    }
}

#[test]
fn match_statements_become_switches() {
    let src = r#"
function name(k) {
	return match (k) { 0 => "a", 1 => "b", 2 => "c", 3 => "d", _ => "z" }
}
function g(k) {
	var x = match (k) { 0 => 10, 1 => 11, 2 => 12, 3 => 13, 4 => 14, 5 => 15 }
	var y = 0
	y = match (k) { 0, 1 => 1, 2, 3 => 2, _ => 3, 7 => 9 }
	var s = "?"
	var ks = "${k}"
	s += match (ks) { "0" => "zero", "1" => "one", "2" => "two", "5" => "five" }
	return [x, y, s]
}
var out = []
for (var k in [0, 1, 2, 3, 4, 5, 7, 9, 1.0, 2.5, null]) {
	push(out, [name(k), g(k)])
}
return out
"#;
    let expected = "[[\"a\", [10, 1, \"?zero\"]], [\"b\", [11, 1, \"?one\"]], [\"c\", [12, 2, \"?two\"]], [\"d\", [13, 2, \"?null\"]], [\"z\", [14, 3, \"?null\"]], [\"z\", [15, 3, \"?five\"]], [\"z\", [null, 9, \"?null\"]], [\"z\", [null, 3, \"?null\"]], [\"b\", [11, 1, \"?null\"]], [\"z\", [null, 3, \"?null\"]], [\"z\", [null, 3, \"?null\"]]]";
    let plain = runs_to(
        &[("main.lsx", src)],
        &CompileOptions {
            optimize: false,
            ..CompileOptions::default()
        },
        expected,
    );
    let c = runs_to(&[("main.lsx", src)], &CompileOptions::default(), expected);
    for (o, p) in c.outputs.iter().zip(&plain.outputs) {
        assert_eq!(o.stats.dispatched, 4, "{}", o.text);
        assert!(
            !o.text.contains("match") && o.text.contains("case 1:"),
            "{}",
            o.text
        );
        let ops = |t: &str| {
            run(
                t,
                &RunOptions {
                    version: o.version,
                    ..RunOptions::default()
                },
            )
            .ops
        };
        assert!(ops(&o.text) < ops(&p.text), "{}", o.text);
    }
}

#[test]
fn unreachable_declarations_removed() {
    let src = r#"
global USED = [1, 2]
global UNUSED = [3, 4]
global EFFECT = debug("init")
class Unused { integer v = 1 }
class Base { integer x = 1 }
class Kept extends Base {
    used() { return this.x }
    dead() { return 0 }
    string() { return "Kept" }
}
function helper(n) { return n + 1 }
function deadHelper() { return helper(1) }
function beforeFight() { }
function f(a) {
    var tmp = [a, a]
    integer t = 1
    Kept k = new Kept()
    return [helper(a), k.used(), count(USED)]
}
return f(2)
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[3, 1, 2]",
    );
    for o in &c.outputs {
        let t = &o.text;
        // UNUSED, Unused, deadHelper, helper (inlined), dead().
        assert!(o.stats.shaken >= 5, "{t}");
        for gone in [
            "UNUSED",
            "class Unused",
            "helper",
            "dead()",
            "var tmp",
            "integer t",
        ] {
            assert!(!t.contains(gone), "{gone}\n{t}");
        }
        for kept in ["EFFECT", "class Base", "k.x", "string()", "beforeFight"] {
            assert!(t.contains(kept), "{kept}\n{t}");
        }
    }
    // Listed methods stay.
    let c = runs_to(
        &[("main.lsx", "class L { a() {} b() {} }\nreturn L.methods")],
        &CompileOptions::default(),
        "[\"a\", \"b\"]",
    );
    assert_eq!(c.outputs[0].stats.shaken, 0);
}

#[test]
fn single_instance_classes_become_static() {
    let src = r#"
global BASE = 3
class Brain {
	integer depth = 2
	integer wide = BASE * 2
	Array<integer> seen = []
	integer calls
	constructor(integer d) { this.depth = d; calls = 0 }
	integer score(integer x) { this.calls++; return this.depth * x + bonus(x) }
	integer bonus(integer x) { var score = 1; return x > 2 ? wide + score : 0 }
	void remember(integer c) { push(seen, c) }
}
class Twice { integer v = 1 }
class Escapes { integer v = 2 m() { return this } }
global BRAIN = new Brain(4)
global T1 = new Twice()
global T2 = new Twice()
global E = new Escapes()
var total = 0
for (var i = 0; i < 50; i++) {
	total += BRAIN.score(i)
	BRAIN.remember(i % 3)
}
return [total, BRAIN.calls, count(BRAIN.seen), BRAIN.wide, T1.v + T2.v, E.m().v]
"#;
    let expected = "[5229, 50, 50, 6, 2, 2]";
    let plain = runs_to(
        &[("main.lsx", src)],
        &CompileOptions {
            optimize: false,
            ..CompileOptions::default()
        },
        expected,
    );
    let c = runs_to(&[("main.lsx", src)], &CompileOptions::default(), expected);
    for (o, p) in c.outputs.iter().zip(&plain.outputs) {
        let t = &o.text;
        assert_eq!(o.stats.singletons, 1, "{t}");
        for s in [
            "static integer depth;",
            "global BRAIN = Brain.__lsxInit(4)",
            "Brain.calls++",
            "bonus(x)",
            "new Twice()",
            "new Escapes()",
        ] {
            assert!(t.contains(s), "{s}\n{t}");
        }
        let ops = |t: &str| {
            run(
                t,
                &RunOptions {
                    version: o.version,
                    ..RunOptions::default()
                },
            )
            .ops
        };
        assert!(ops(t) < ops(&p.text), "{t}");
    }
}

#[test]
fn unrolled_loops() {
    let src = r#"
@define global N = 4
var a = [0, 0, 0, 0]
var s = 0
for (var i in unroll(N)) {
	a[i] = i * 3 + 1
	s += a[i] << i
}
for (var k : var v in unroll([5, 7, 9])) s += k * v
for (var i in unroll(1, 3)) for (var j in unroll(i)) s += i * 10 + j
var loop = 0
for (var i = 0; i < 4; i++) { loop += i }
return [a, s, loop]
"#;
    for optimize in [false, true] {
        let c = runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                optimize,
                ..CompileOptions::default()
            },
            "[[1, 4, 7, 10], 193, 6]",
        );
        for o in &c.outputs {
            assert!(!o.text.contains("unroll"), "{}", o.text);
            assert!(
                o.text.contains("a[3] = 10;") && o.text.contains("s += 21;"),
                "{}",
                o.text
            );
        }
    }
    for (src, error) in [
        (
            "for (var i in unroll(3)) { if (i) break }",
            "unroll: the body may not break",
        ),
        (
            "for (var i in unroll(3)) { i = 2 }",
            "unroll: the body assigns `i`",
        ),
        (
            "var n = 3\nfor (var i in unroll(n)) {}",
            "unroll(n): n must be a literal",
        ),
        ("for (var i in unroll(5000)) {}", "unroll: 5000 copies"),
        ("function unroll(n) { return [] }", "`unroll` is reserved"),
    ] {
        let c = build(&[("main.lsx", src)], &CompileOptions::default());
        assert!(
            c.errors
                .first()
                .is_some_and(|e| e.message.starts_with(error)),
            "{src}: {:?}",
            c.errors
        );
    }
}

#[test]
fn literal_indexed_arrays_become_variables() {
    let src = r#"
@define global W = 6
function plain(integer seed) {
	var f = [0, 0, 0, 0, 0, 0]
	for (var i = 0; i < W; i++) f[i] = (seed >> i) & 0xFF
	var t = 0
	for (var r = 0; r < 20; r++) {
		for (var i = 0; i < W; i++) {
			f[i] = (f[i] << 1 | f[(i + 1) % W] >> 7) & 0xFF
			t += f[i]
		}
	}
	return t
}
function rolled(integer seed) {
	var f = [0, 0, 0, 0, 0, 0]
	for (var i in unroll(W)) f[i] = (seed >> i) & 0xFF
	var t = 0
	for (var r = 0; r < 20; r++) {
		for (var i in unroll(W)) {
			f[i] = (f[i] << 1 | f[(i + 1) % W] >> 7) & 0xFF
			t += f[i]
		}
	}
	return t
}
var x = 0
var y = 0
for (var s = 1; s < 30; s++) { x += plain(s * 977); y += rolled(s * 977) }
return [x, y]
"#;
    let expected = "[463222, 463222]";
    let plain = runs_to(
        &[("main.lsx", src)],
        &CompileOptions {
            optimize: false,
            ..CompileOptions::default()
        },
        expected,
    );
    let c = runs_to(&[("main.lsx", src)], &CompileOptions::default(), expected);
    for (o, p) in c.outputs.iter().zip(&plain.outputs) {
        let t = &o.text;
        // Both arrays: `plain`'s small loops are unrolled automatically (autounroll).
        assert_eq!(o.stats.scalars, 2, "{t}");
        assert!(
            t.contains("f_5 = (f_5 << 1 | f_0 >> 7) & 0xFF;") && !t.contains("f[i]"),
            "{t}"
        );
        let ops = |t: &str| {
            run(
                t,
                &RunOptions {
                    version: o.version,
                    ..RunOptions::default()
                },
            )
            .ops
        };
        assert!(ops(t) * 10 < ops(&p.text) * 9, "{t}");
    }
    // In-place updates of non-numbers stay on the array.
    let src = "var m = [[1], 2]\nvar b = m[0]\nm[0] += 2\nm[1]++\nreturn [b, m[0], m[1]]";
    let c = build(&[("main.lsx", src)], &CompileOptions::default());
    assert!(c.errors.is_empty(), "{:?}", c.errors);
    for o in &c.outputs {
        assert_eq!(o.stats.scalars, 0, "{}", o.text);
    }
}

/// A piece of sprout's reach.ls written once (unroll, @comptime calls and bounds, an array of
/// words): the optimised output costs no more than the generated code.
#[test]
fn readable_reach_matches_generated() {
    let src = r#"
// reachCellsRuns, written once: the 12 words of a cell set, three rows (lanes) per word.
@define global WORDS = 12
@define global LANE = 262143                // one lane's 18 bits
@define global STARTS = 18014329789743103   // bits whose lower neighbour is in the same lane
@define global ENDS = 18014364149612543     // bits whose higher neighbour is in the same lane

/** The id rows held by word i: i, i + 12, i + 24 (35 rows: the last words hold two). */
@comptime function wordRows(i) {
	var rows = []
	for (var R = i; R < 35; R += WORDS) push(rows, R)
	return rows
}

/** How many rows word i holds. */
@comptime function lanes(i) { return count(wordRows(i)) }

/** The id of row R's first cell. */
@comptime function rowStart(R) { return 35 * (R \ 2) + (R % 2 ? 18 : 0) }

/** Lane L of word v (of a word holding n lanes): the top lane needs no mask. */
@inline function lane(v, L, n) {
	return L == n - 1 ? (L == 0 ? v : v >> 18 * L) : (L == 0 ? v & LANE : (v >> 18 * L) & LANE)
}

global rr = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]

/** The cells of rr: each run of consecutive ids of a lane added as one range. */
function reachCellsRuns() {
	var out = <>
	var w; var x; var s; var e
	for (var i in unroll(WORDS)) {
		if (w = rr[i]) {
			s = w & ~(w << 1 & STARTS)
			e = w & ~(w >> 1 & ENDS)
			for (var L : var R in unroll(wordRows(i))) {
				if (x = lane(s, L, lanes(i))) {
					w = lane(e, L, lanes(i))
					do {
						setPutAll(out, <rowStart(R) + trailingZeros(x)..rowStart(R) + trailingZeros(w)>)
						x &= x - 1
						w &= w - 1
					} while (x)
				}
			}
		}
	}
	return out
}

global TESTS = [[10424637444875941, 5561350703054914, 2932438711730689, 285905251271188, 197915029111408, 572990924259354, 17926786302985291, 5725255293215978, 202318880471970, 3418454321272641, 49959635674149, 24778150594], [9711300137521664, 3431647739643160, 995129477890516, 4927547276026112, 1847207523291200, 601439839766099, 9640562049319473, 5001148243387030, 2580973628686850, 2113407803457667, 4757930410813440, 39325456], [4398046545920, 0, 0, 281474976710912, 9007199254790144, 2048, 70368744177680, 3221227544, 8388608, 2147483648, 140737488355328, 0], [10516825462625855, 7175099238121397, 15920914443455359, 8725672201404150, 11222084970322906, 1931801049018751, 12207843165732739, 8443093330753015, 17943746128301503, 7236950229366895, 13299609665456734, 10733080413]]

var total = 0
for (var t in TESTS) {
	for (var i in unroll(WORDS)) rr[i] = t[i]
	total += setSize(reachCellsRuns())
}
return total
"#;
    let generated = r#"
global rr0, rr1, rr2, rr3, rr4, rr5, rr6, rr7, rr8, rr9, rr10, rr11;
function reachCellsRuns() {
	var out = <>; var w; var x; var s; var e;
	if (w = rr0) {
		s = w & ~(w << 1 & 18014329789743103); e = w & ~(w >> 1 & 18014364149612543);
		if (x = s & 262143) { w = e & 262143; do { setPutAll(out, <0 + trailingZeros(x)..0 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = (s >> 18) & 262143) { w = (e >> 18) & 262143; do { setPutAll(out, <210 + trailingZeros(x)..210 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = s >> 36) { w = e >> 36; do { setPutAll(out, <420 + trailingZeros(x)..420 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
	}
	if (w = rr1) {
		s = w & ~(w << 1 & 18014329789743103); e = w & ~(w >> 1 & 18014364149612543);
		if (x = s & 262143) { w = e & 262143; do { setPutAll(out, <18 + trailingZeros(x)..18 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = (s >> 18) & 262143) { w = (e >> 18) & 262143; do { setPutAll(out, <228 + trailingZeros(x)..228 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = s >> 36) { w = e >> 36; do { setPutAll(out, <438 + trailingZeros(x)..438 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
	}
	if (w = rr2) {
		s = w & ~(w << 1 & 18014329789743103); e = w & ~(w >> 1 & 18014364149612543);
		if (x = s & 262143) { w = e & 262143; do { setPutAll(out, <35 + trailingZeros(x)..35 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = (s >> 18) & 262143) { w = (e >> 18) & 262143; do { setPutAll(out, <245 + trailingZeros(x)..245 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = s >> 36) { w = e >> 36; do { setPutAll(out, <455 + trailingZeros(x)..455 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
	}
	if (w = rr3) {
		s = w & ~(w << 1 & 18014329789743103); e = w & ~(w >> 1 & 18014364149612543);
		if (x = s & 262143) { w = e & 262143; do { setPutAll(out, <53 + trailingZeros(x)..53 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = (s >> 18) & 262143) { w = (e >> 18) & 262143; do { setPutAll(out, <263 + trailingZeros(x)..263 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = s >> 36) { w = e >> 36; do { setPutAll(out, <473 + trailingZeros(x)..473 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
	}
	if (w = rr4) {
		s = w & ~(w << 1 & 18014329789743103); e = w & ~(w >> 1 & 18014364149612543);
		if (x = s & 262143) { w = e & 262143; do { setPutAll(out, <70 + trailingZeros(x)..70 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = (s >> 18) & 262143) { w = (e >> 18) & 262143; do { setPutAll(out, <280 + trailingZeros(x)..280 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = s >> 36) { w = e >> 36; do { setPutAll(out, <490 + trailingZeros(x)..490 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
	}
	if (w = rr5) {
		s = w & ~(w << 1 & 18014329789743103); e = w & ~(w >> 1 & 18014364149612543);
		if (x = s & 262143) { w = e & 262143; do { setPutAll(out, <88 + trailingZeros(x)..88 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = (s >> 18) & 262143) { w = (e >> 18) & 262143; do { setPutAll(out, <298 + trailingZeros(x)..298 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = s >> 36) { w = e >> 36; do { setPutAll(out, <508 + trailingZeros(x)..508 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
	}
	if (w = rr6) {
		s = w & ~(w << 1 & 18014329789743103); e = w & ~(w >> 1 & 18014364149612543);
		if (x = s & 262143) { w = e & 262143; do { setPutAll(out, <105 + trailingZeros(x)..105 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = (s >> 18) & 262143) { w = (e >> 18) & 262143; do { setPutAll(out, <315 + trailingZeros(x)..315 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = s >> 36) { w = e >> 36; do { setPutAll(out, <525 + trailingZeros(x)..525 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
	}
	if (w = rr7) {
		s = w & ~(w << 1 & 18014329789743103); e = w & ~(w >> 1 & 18014364149612543);
		if (x = s & 262143) { w = e & 262143; do { setPutAll(out, <123 + trailingZeros(x)..123 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = (s >> 18) & 262143) { w = (e >> 18) & 262143; do { setPutAll(out, <333 + trailingZeros(x)..333 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = s >> 36) { w = e >> 36; do { setPutAll(out, <543 + trailingZeros(x)..543 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
	}
	if (w = rr8) {
		s = w & ~(w << 1 & 18014329789743103); e = w & ~(w >> 1 & 18014364149612543);
		if (x = s & 262143) { w = e & 262143; do { setPutAll(out, <140 + trailingZeros(x)..140 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = (s >> 18) & 262143) { w = (e >> 18) & 262143; do { setPutAll(out, <350 + trailingZeros(x)..350 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = s >> 36) { w = e >> 36; do { setPutAll(out, <560 + trailingZeros(x)..560 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
	}
	if (w = rr9) {
		s = w & ~(w << 1 & 18014329789743103); e = w & ~(w >> 1 & 18014364149612543);
		if (x = s & 262143) { w = e & 262143; do { setPutAll(out, <158 + trailingZeros(x)..158 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = (s >> 18) & 262143) { w = (e >> 18) & 262143; do { setPutAll(out, <368 + trailingZeros(x)..368 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = s >> 36) { w = e >> 36; do { setPutAll(out, <578 + trailingZeros(x)..578 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
	}
	if (w = rr10) {
		s = w & ~(w << 1 & 18014329789743103); e = w & ~(w >> 1 & 18014364149612543);
		if (x = s & 262143) { w = e & 262143; do { setPutAll(out, <175 + trailingZeros(x)..175 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = (s >> 18) & 262143) { w = (e >> 18) & 262143; do { setPutAll(out, <385 + trailingZeros(x)..385 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = s >> 36) { w = e >> 36; do { setPutAll(out, <595 + trailingZeros(x)..595 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
	}
	if (w = rr11) {
		s = w & ~(w << 1 & 18014329789743103); e = w & ~(w >> 1 & 18014364149612543);
		if (x = s & 262143) { w = e & 262143; do { setPutAll(out, <193 + trailingZeros(x)..193 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
		if (x = (s >> 18) & 262143) { w = (e >> 18) & 262143; do { setPutAll(out, <403 + trailingZeros(x)..403 + trailingZeros(w)>); x &= x - 1; w &= w - 1; } while (x); }
	}
	return out;
}
global TESTS = [[10424637444875941, 5561350703054914, 2932438711730689, 285905251271188, 197915029111408, 572990924259354, 17926786302985291, 5725255293215978, 202318880471970, 3418454321272641, 49959635674149, 24778150594], [9711300137521664, 3431647739643160, 995129477890516, 4927547276026112, 1847207523291200, 601439839766099, 9640562049319473, 5001148243387030, 2580973628686850, 2113407803457667, 4757930410813440, 39325456], [4398046545920, 0, 0, 281474976710912, 9007199254790144, 2048, 70368744177680, 3221227544, 8388608, 2147483648, 140737488355328, 0], [10516825462625855, 7175099238121397, 15920914443455359, 8725672201404150, 11222084970322906, 1931801049018751, 12207843165732739, 8443093330753015, 17943746128301503, 7236950229366895, 13299609665456734, 10733080413]];
var total = 0;
for (var t in TESTS) {
	rr0 = t[0]; rr1 = t[1]; rr2 = t[2]; rr3 = t[3]; rr4 = t[4]; rr5 = t[5]; rr6 = t[6]; rr7 = t[7]; rr8 = t[8]; rr9 = t[9]; rr10 = t[10]; rr11 = t[11];
	total += setSize(reachCellsRuns());
}
return total;
"#;
    let reference = run(
        generated,
        &RunOptions {
            version: Version::V4,
            ..RunOptions::default()
        },
    );
    let expected = reference.result.clone().expect("the generated code runs");
    let c = runs_to(&[("main.lsx", src)], &CompileOptions::default(), &expected);
    for o in &c.outputs {
        let t = &o.text;
        assert!(
            t.contains("<(210 + trailingZeros(x)) .. (210 + trailingZeros(w))>"),
            "{t}"
        );
        // (the test table `TESTS` is a build-time field; the reach code reads none)
        assert!(
            !t.contains("rr[") && !t.replace("Lsx.TESTS", "").contains("Lsx."),
            "{t}"
        );
        let ops = run(
            t,
            &RunOptions {
                version: o.version,
                ..RunOptions::default()
            },
        )
        .ops;
        assert!(ops <= reference.ops, "{ops} > {}\n{t}", reference.ops);
    }
}

#[test]
fn comptime_calls() {
    let src = "@comptime function sq(x) { return x * x }\n@comptime function evens(n) { var r = []\nfor (var i = 0; i < n; i += 2) push(r, i)\nreturn r }\nvar s = 0\nfor (var k in unroll(evens(7))) s += sq(k) + sq(3)\nreturn [s, sq(4), evens(3)]";
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[92, 16, [0, 2]]",
    );
    for o in &c.outputs {
        assert!(
            !o.text.contains("sq") && !o.text.contains("evens"),
            "{}",
            o.text
        );
    }
    let c = build(
        &[(
            "main.lsx",
            "@comptime function sq(x) { return x * x }\nvar y = 2\nreturn sq(y)",
        )],
        &CompileOptions::default(),
    );
    assert!(
        c.errors[0]
            .message
            .contains("the arguments of a call must be literals"),
        "{:?}",
        c.errors
    );
}

#[test]
fn debug_builds() {
    let src = r#"
@debug function trace(x) { debug("trace " + x) }
@debug global CHECKS = 0
function half(integer n) {
	assert(n % 2 == 0, "odd " + n)
	trace(n)
	if (n > 100) assert(n < 1000)
	return n \ 2
}
var s = 0
for (var i = 0; i < 10; i++) s += half(i * 2)
return s
"#;
    let release = runs_to(&[("main.lsx", src)], &CompileOptions::default(), "45");
    for o in &release.outputs {
        assert!(
            !o.text.contains("trace") && !o.text.contains("debugE"),
            "{}",
            o.text
        );
    }
    let debug = CompileOptions {
        features: vec!["debug".into()],
        ..CompileOptions::default()
    };
    let c = runs_to(&[("main.lsx", src)], &debug, "45");
    for o in &c.outputs {
        assert!(
            o.text.contains("debugE('Assertion failed: n < 1000')")
                && o.text.contains("'Assertion failed: ' + (\"odd \" + n)"),
            "{}",
            o.text
        );
    }
    // A failing check logs and goes on.
    let c = runs_to(
        &[("main.lsx", "var x = 3\nassert(x == 2)\nreturn x")],
        &debug,
        "3",
    );
    for o in &c.outputs {
        let r = run(
            &o.text,
            &RunOptions {
                version: o.version,
                ..RunOptions::default()
            },
        );
        assert!(
            format!("{:?}", r.logs).contains("Assertion failed: x == 2"),
            "{:?}",
            r.logs
        );
    }
    let c = build(
        &[(
            "main.lsx",
            "@debug function t() { return 1 }\nvar y = t()\nreturn y",
        )],
        &CompileOptions::default(),
    );
    assert!(
        c.errors[0].message.contains("`t` is debug-only"),
        "{:?}",
        c.errors
    );
}

#[test]
fn modules_are_bundled() {
    let geo = r#"
var calls = 0
function helper(x) { return x * 2 }
export function dist(a, b) { calls++; return abs(a - b) + helper(0) }
export function used() { return calls }
export class Pt {
	integer x
	constructor(integer x) { this.x = x }
	integer far(Pt o) { return dist(x, o.x) }
}
"#;
    let util = r#"
export { dist } from "geo.lsx"
function helper(x) { return x + 100 }
export function bump(v) { var helper = 5; return v + helper }
export function wrap(v) { return helper(v) }
"#;
    let main = r#"
import { Pt, used } from "geo.lsx"
import { bump as b2, wrap } from "util.lsx"
import * as U from "util.lsx"
function helper(x) { return -x }
var p = new Pt(3)
var q = new Pt(10)
var r = [p.far(q), U.dist(1, 9), b2(1), wrap(1), helper(4), used()]
return r
"#;
    let files = [("main.lsx", main), ("geo.lsx", geo), ("util.lsx", util)];
    for optimize in [false, true] {
        let c = runs_to(
            &files,
            &CompileOptions {
                optimize,
                ..CompileOptions::default()
            },
            "[7, 8, 6, 101, -4, 2]",
        );
        let v4 = &c.outputs[0].text;
        assert!(!v4.contains("import") && !v4.contains("export"), "{v4}");
        if !optimize {
            for s in [
                "function geo_helper(",
                "function util_helper(",
                "var helper_1 = 5",
                "global calls = 0",
            ] {
                assert!(v4.contains(s), "{s}\n{v4}");
            }
        }
    }
    let c = build(
        &[
            (
                "main.lsx",
                "import { helper } from \"geo.lsx\"\nreturn helper(1)",
            ),
            ("geo.lsx", geo),
        ],
        &CompileOptions::default(),
    );
    assert!(
        c.errors[0]
            .message
            .contains("`helper` is not exported by \"geo.lsx\""),
        "{:?}",
        c.errors
    );
}

#[test]
fn destructuring_and_tuple_returns() {
    let src = r#"
function minmax(a) {
	var lo = a[0]
	var hi = a[0]
	for (var x in a) { if (x < lo) lo = x; if (x > hi) hi = x }
	return [lo, hi]
}
var [lo, hi] = minmax([5, 3, 9, 1])
var [p, q] = [1, 2]
[p, q] = [q, p]
var [_, second, third] = [10, 20, 30]
var s = 0
for (var i = 0; i < 20; i++) {
	var [l, h] = minmax([i, 2 * i, i - 3])
	s += h - l
}
return [lo, hi, p, q, second, third, s]
"#;
    let expected = "[1, 9, 2, 1, 20, 30, 250]";
    let plain = runs_to(
        &[("main.lsx", src)],
        &CompileOptions {
            optimize: false,
            ..CompileOptions::default()
        },
        expected,
    );
    let c = runs_to(&[("main.lsx", src)], &CompileOptions::default(), expected);
    for (o, p) in c.outputs.iter().zip(&plain.outputs) {
        let t = &o.text;
        assert_eq!(o.stats.tuples, 1, "{t}");
        assert!(
            t.contains("__lsxR1 = hi;")
                && t.contains("var l = minmax([i, 2 * i, i - 3]), h = __lsxR1;"),
            "{t}"
        );
        let ops = |t: &str| {
            run(
                t,
                &RunOptions {
                    version: o.version,
                    ..RunOptions::default()
                },
            )
            .ops
        };
        assert!(ops(t) < ops(&p.text), "{t}");
    }
    // Skipped values and effects keep their order.
    let src = r#"
global calls = []
function note(x) { push(calls, x); return x }
function pair(a) { if (a > 5) return [note(a), note(-a)]; return [a, a * 2] }
function trio(a) { return [a, a + 1, a + 2] }
var x = 0
var y = 0
[x, y] = pair(7)
var [u, _, w] = trio(1)
var [m, n] = pair(2)
var [_, z] = pair(9)
return [x, y, u, w, m, n, z, calls]
"#;
    for optimize in [false, true] {
        runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                optimize,
                ..CompileOptions::default()
            },
            "[7, -7, 1, 3, 2, 4, -9, [7, -7, 9, -9]]",
        );
    }
}

#[test]
fn flag_enums_and_exhaustive_matches() {
    let src = r#"
@flags enum Perm { R, W, X, RW = 3 }
enum Dir { N, E, S, W }
function turn(Dir d) {
	return match (d) { Dir.N => Dir.E, Dir.E => Dir.S, Dir.S => Dir.W, Dir.W => Dir.N }
}
var p = Perm.R | Perm.X
var can = (p & Perm.W) != 0
return [Perm.R, Perm.W, Perm.X, Perm.RW, p, can, turn(Dir.W), (p & Perm.RW) == Perm.R]
"#;
    for optimize in [false, true] {
        let c = runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                optimize,
                ..CompileOptions::default()
            },
            "[1, 2, 4, 3, 5, false, 0, true]",
        );
        assert!(
            c.outputs[1].text.contains("R = 1, W = 2, X = 4, RW = 3"),
            "{}",
            c.outputs[1].text
        );
    }
    let c = build(
        &[(
            "main.lsx",
            "enum Dir { N, E, S, W }\nfunction f(Dir d) { return match (d) { Dir.N => 1, Dir.S => 2 } }\nreturn f(Dir.N)",
        )],
        &CompileOptions::default(),
    );
    assert!(
        c.errors[0].message.starts_with("match on Dir misses E, W"),
        "{:?}",
        c.errors
    );
}

#[test]
fn extension_methods() {
    let src = r#"
@extension function sum(Array a) { var s = 0; for (var x in a) s += x; return s }
@extension function where(Array a, f) { var r = []; for (var x in a) if (f(x)) push(r, x); return r }
@extension @inline function twice(n) { return n * 2 }
var xs = [1, 2, 3, 4, 5, 6]
return [xs.sum(), xs.where((x) => x % 2 == 0).sum(), (7).twice(), xs.where((x) => x > 3).sum().twice()]
"#;
    for optimize in [false, true] {
        let c = runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                optimize,
                ..CompileOptions::default()
            },
            "[21, 12, 14, 30]",
        );
        assert!(
            c.outputs[0].text.contains("sum(where(xs, "),
            "{}",
            c.outputs[0].text
        );
    }
    let c = build(
        &[(
            "main.lsx",
            "@extension function size(a) { return count(a) }\nclass B { size() { return 0 } }\nreturn [1].size()",
        )],
        &CompileOptions::default(),
    );
    assert!(
        c.errors[0].message.contains("B.size has the same name"),
        "{:?}",
        c.errors
    );
}

#[test]
fn operator_overloading() {
    let src = r#"
class Vec {
	integer x
	integer y
	constructor(integer x, integer y) { this.x = x; this.y = y }
	@operator("+") Vec plus(Vec o) { return new Vec(x + o.x, y + o.y) }
	@operator("*") Vec times(integer k) { return new Vec(x * k, y * k) }
	@operator("-") Vec negate() { return new Vec(-x, -y) }
	@operator("==") boolean same(o) { return o != null && o instanceof Vec && x == o.x && y == o.y }
	string string() { return "(" + x + ", " + y + ")" }
}
class Vec3 extends Vec {
	constructor(integer x, integer y) { super(x, y) }
}
var a = new Vec(1, 2)
var b = new Vec(10, 20)
Vec c = a + b + a * 3
var d = -c
var e = new Vec3(1, 1) + a
a += b
return [string(c), string(d), string(e), string(a), a == new Vec(11, 22), [1, 2] + [3]]
"#;
    for optimize in [false, true] {
        let c = runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                optimize,
                ..CompileOptions::default()
            },
            r#"["(14, 28)", "(-14, -28)", "(2, 3)", "(11, 22)", true, [1, 2, 3]]"#,
        );
        let t = &c.outputs[0].text;
        // Optimised: the locals are declared `Vec` and the single-return methods inlined.
        let calls = if optimize {
            t.contains("Vec a = new Vec(1, 2);") && t.contains("a = new Vec(a.x + b.x, a.y + b.y);")
        } else {
            t.contains("a.plus(b).plus(a.times(3))") && t.contains("a = a.plus(b);")
        };
        assert!(calls && t.contains("[1, 2] + [3]"), "{t}");
    }
}

#[test]
fn interfaces() {
    let src = r#"
interface Named {
	name()
	greet() { return "I am " + name() }
}
interface Shape extends Named {
	area()
	describe() { return greet() + ", area " + area() }
}
class Square implements Shape {
	integer side
	constructor(integer side) { this.side = side }
	name() { return "square" }
	area() { return side * side }
}
class Rect implements Shape {
	integer w
	integer h
	constructor(integer w, integer h) { this.w = w; this.h = h }
	name() { return "rect" }
	area() { return w * h }
	greet() { return "rect " + w + "x" + h }
}
class Big extends Square {
	constructor() { super(10) }
	name() { return "big" }
}
Array<Shape> shapes = [new Square(3), new Rect(2, 5), new Big()]
function total(Array<Shape> xs) { var t = 0; for (Shape s in xs) t += s.area(); return t }
var x = 4
return [total(shapes), arrayMap(shapes, (Shape s) => s.describe()), shapes[2] instanceof Shape, x instanceof Shape, shapes[0] instanceof Named]
"#;
    for optimize in [false, true] {
        let c = runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                optimize,
                ..CompileOptions::default()
            },
            r#"[119, ["I am square, area 9", "rect 2x5, area 10", "I am big, area 100"], true, false, true]"#,
        );
        let t = &c.outputs[0].text;
        assert!(
            !t.contains("interface") && !t.contains("implements") && t.contains("Array<any>"),
            "{t}"
        );
    }
    let errors = |src: &str| {
        build(&[("main.lsx", src)], &CompileOptions::default())
            .errors
            .into_iter()
            .map(|e| e.message)
            .collect::<Vec<_>>()
    };
    let e = errors("interface I { m(a) }\nclass C implements I { }\nreturn 0");
    assert!(e[0].contains("has no method m(1 parameters)"), "{e:?}");
    let e = errors("interface I { m(a) }\nclass C implements I { m() { return 0 } }\nreturn 0");
    assert!(e[0].contains("does not take 1 arguments"), "{e:?}");
    let e = errors(
        "interface I { m() { return 1 } }\ninterface J { m() { return 2 } }\nclass C implements I, J { }\nreturn 0",
    );
    assert!(e[0].contains("both have a default"), "{e:?}");
    let e = errors("interface I { m() }\nclass C extends I { }\nreturn 0");
    assert!(e[0].contains("use implements"), "{e:?}");
    let e = errors("interface I extends J { }\ninterface J extends I { }\nreturn 0");
    assert!(e[0].contains("extends itself"), "{e:?}");
}

#[test]
fn monomorphised_generics() {
    let src = r#"
class Vec {
	integer x
	integer y
	constructor(integer x, integer y) { this.x = x; this.y = y }
	static Vec zero() { return new Vec(0, 0) }
	@operator("+") Vec plus(Vec o) { return new Vec(x + o.x, y + o.y) }
	@operator("<") boolean less(Vec o) { return x * x + y * y < o.x * o.x + o.y * o.y }
	string string() { return "(" + x + ", " + y + ")" }
}
function sum<T>(Array<T> xs, T zero) {
	var acc = zero
	for (T x in xs) acc = acc + x
	return acc
}
function best<T>(Array<T> xs) {
	var b = xs[0]
	for (T x in xs) if (b < x) b = x
	return b
}
function total<T>(Array<T> xs) { return sum(xs, T.zero()) }
var vs = [new Vec(1, 2), new Vec(3, 4), new Vec(-5, 0)]
return [string(sum(vs, new Vec(0, 0))), sum([1, 2, 3], 0), string(best(vs)), best([3, 9, 2]), string(total(vs)), sum(["a", "b"], "")]
"#;
    for optimize in [false, true] {
        let c = runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                optimize,
                ..CompileOptions::default()
            },
            r#"["(-1, 6)", 6, "(3, 4)", 9, "(-1, 6)", "ab"]"#,
        );
        let t = &c.outputs[0].text;
        assert!(
            t.contains("acc = acc.plus(x)")
                && t.contains("b.less(x)")
                && (t.contains("Vec.zero()") || optimize)
                && !t.contains("sum_integer")
                && !t.contains("Vec zero)"),
            "{t}"
        );
    }
    let c = build(
        &[(
            "main.lsx",
            "class A { static A make() { return new A() } }\nfunction make<T>(T x) { return T.make() }\nfunction g(x) { return make(x) }\nreturn g(new A())",
        )],
        &CompileOptions::default(),
    );
    assert!(
        c.errors[0].message.contains("must determine them"),
        "{:?}",
        c.errors
    );
}

#[test]
fn comprehensions_and_pipelines() {
    let lifted = r#"
function twice(x) { return x * 2 }
function add(x, y) { return x + y }
var xs = [1, 2, 3, 4, 5, 6]
var evens = [x * x for x in xs if x % 2 == 0]
var pairs = [x + y for x in [1, 2] for y in [10, 20]]
var keys = [k + ":" + v for k : v in ["a", "b"]]
var total = 0
total = xs |> sum
var piped = 5 |> twice |> add(1)
var mapped = xs |> arrayMap((x) => x + 1) |> count
var x = 3
var inline = count([y for y in xs if y > x]) + 1
return [evens, pairs, keys, total, piped, mapped, inline, x]
"#;
    let kept = r#"
var xs = [1, 2, 3, 4, 5, 6]
var n = 0
while (count([z for z in xs if z > n]) > 2) n++
var f = (k) => [k * z for z in xs]
var nested = [[a * b for b in [1, 2]] for a in [1, 2, 3]]
return [n, f(10), nested, [x for x in xs if x > 1 if x < 4] |> count]
"#;
    for optimize in [false, true] {
        let options = CompileOptions {
            optimize,
            ..CompileOptions::default()
        };
        let c = runs_to(
            &[("main.lsx", lifted)],
            &options,
            r#"[[4, 16, 36], [11, 21, 12, 22], ["0:a", "1:b"], 21.0, 11, 6, 4, 3]"#,
        );
        let t = &c.outputs[0].text;
        assert!(
            !t.contains("function ()")
                && t.contains("push(evens, ")
                && (optimize || t.contains("add(twice(5), 1)")),
            "{t}"
        );
        let c = runs_to(
            &[("main.lsx", kept)],
            &options,
            "[4, [10, 20, 30, 40, 50, 60], [[1, 2], [2, 4], [3, 6]], 2]",
        );
        let t = &c.outputs[0].text;
        assert!(
            t.contains("while (count((function ()") && t.contains("push(nested, "),
            "{t}"
        );
    }
}

#[test]
fn payload_enums_option_result() {
    let src = r#"
enum Shape {
	Circle(r), Rect(w, h), Empty

	real area() { return match (this) { Circle(r) -> 3 * r * r, Rect(w, h) -> w * h, Empty -> 0 } }
	string name() { return match (this) { Circle(_) -> "circle", Rect(_, _) -> "rect", _ -> "empty" } }
}
function find(Array xs, integer x) -> Option {
	for (var i in xs) if (i == x) return Some(i * 10)
	return None
}
function parse(string s) -> Result {
	if (s == "") return Err("empty")
	return Ok(length(s))
}
var shapes = [Circle(2), Rect(3, 4), Empty]
var total = 0
for (Shape s in shapes) total += s.area()
var hit = find([1, 2, 3], 2)
var miss = find([1, 2, 3], 7)
Option o = Some(5)
var r = parse("abc")
var bad = parse("")
var described = match (find([4], 4)) { Some(v) -> "found " + v, None -> "nothing" }
return [total, Shape.Empty.name(), hit.unwrapOr(-1), miss.unwrapOr(-1), miss.isNone(), o.map((x) => x + 1).unwrapOr(0),
	r.unwrapOr(0), bad.isErr(), bad.unwrapErr(), r.map((n) => n * 2).ok().unwrapOr(0), described, hit.okOr("none").isOk()]
"#;
    for optimize in [false, true] {
        let c = runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                optimize,
                ..CompileOptions::default()
            },
            r#"[24.0, "empty", 20, -1, true, 6, 3, true, "empty", 6, "found 40", true]"#,
        );
        let t = &c.outputs[0].text;
        assert!(
            t.contains("[1, 3, 4]") && !t.contains("Option_expect") && !t.contains("enum "),
            "{t}"
        );
    }
    let errors = |src: &str| {
        build(&[("main.lsx", src)], &CompileOptions::default())
            .errors
            .into_iter()
            .map(|e| e.message)
            .collect::<Vec<_>>()
    };
    let e = errors("enum S { A(x), B }\nvar s = A(1)\nreturn match (s) { A(v) -> v }");
    assert!(e[0].contains("misses B"), "{e:?}");
    let e = errors("function f(x) { return x.unwrapOr(0) }\nreturn f(Some(1))");
    assert!(
        e[0].contains("the type of this value is not known"),
        "{e:?}"
    );
    let e = errors("var o = Some(null)\nreturn o");
    assert!(e[0].contains("cannot hold null"), "{e:?}");
}

#[test]
fn try_operator() {
    let src = r#"
function half(integer n) -> Result {
	if (n % 2 == 1) return Err("odd " + n)
	return Ok(n \ 2)
}
function quarter(integer n) -> Result {
	var h = half(n)?
	var q = half(h)?
	return Ok(q)
}
function first(Array xs) -> Option {
	return count(xs) > 0 ? Some(xs[0]) : None
}
function firstOfFirst(Array xss) -> Option {
	var xs = first(xss)?
	return first(xs)
}
var t = true ? 1 : 2
return [quarter(8).unwrapOr(-1), quarter(6).unwrapErr(), firstOfFirst([[7, 8]]).unwrapOr(0), firstOfFirst([]).isNone(), firstOfFirst([[]]).isNone(), t]
"#;
    for optimize in [false, true] {
        let c = runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                optimize,
                ..CompileOptions::default()
            },
            r#"[2, "odd 3", 7, true, true, 1]"#,
        );
        let t = &c.outputs[0].text;
        assert!(t.contains("[0] == 1) {") && t.contains("== null) {"), "{t}");
    }
    let e = build(
        &[(
            "main.lsx",
            "function f(x) { var y = x?\nreturn y }\nreturn f(Some(1))",
        )],
        &CompileOptions::default(),
    )
    .errors;
    assert!(e[0].message.contains("not known to be an Option"), "{e:?}");
    let e = build(
        &[("main.lsx", "function f() -> Option { return Some(1) }\nfunction g() -> Option { return Some(f()?) }\nreturn g()")],
        &CompileOptions::default(),
    )
    .errors;
    assert!(e[0].message.contains("ends a statement value"), "{e:?}");
}

/// Every lsx feature in one multi-file program (modules, records-style classes with
/// operators, an extension, a generic function, a payload enum with methods and matches, an
/// interface with a default method, Result with `?`, Option, comprehensions, a pipeline,
/// destructuring, v5 string methods): the same result in v4 and v5, optimised or not
/// (also checked on the Java generator: identical results and operation counts).
#[test]
fn every_feature_together() {
    const GEO: &str = r#"export class Vec {
	integer x
	integer y
	constructor(integer x, integer y) { this.x = x; this.y = y }
	static Vec zero() { return new Vec(0, 0) }
	@operator("+") Vec plus(Vec o) { return new Vec(x + o.x, y + o.y) }
	@operator("-") Vec minus(Vec o) { return new Vec(x - o.x, y - o.y) }
	@operator("<") boolean less(Vec o) { return x * x + y * y < o.x * o.x + o.y * o.y }
	string string() { return "(" + x + ", " + y + ")" }
}
export @extension function norm1(Vec v) { return abs(v.x) + abs(v.y) }
export function sum<T>(Array<T> xs, T zero) {
	var acc = zero
	for (T x in xs) acc = acc + x
	return acc
}
"#;
    const PLAN: &str = r#"import { Vec, norm1, sum } from "geo"
export enum Action {
	Move(to), Strike(target, damage), Rest
	cost() { return match (this) { Move(to) -> to.norm1(), Strike(t, d) -> 3, Rest -> 0 } }
	describe() {
		return match (this) {
			Move(to) -> "move " + to.string(),
			Strike(t, d) -> "strike " + t + " for " + d,
			Rest -> "rest"
		}
	}
}
interface Scored {
	score()
	better(o) { return score() > o.score() }
}
export class Plan implements Scored {
	Array<Action> actions
	constructor(Array<Action> actions) { this.actions = actions }
	score() {
		var s = 0
		for (var a in actions) s += match (a) { Strike(t, d) -> d, Move(to) -> -1, Rest -> 0 }
		return s
	}
	integer cost() { return sum([a.cost() for a in actions], 0) }
}
export function budget(Plan p, integer tp) -> Result {
	var c = p.cost()
	if (c > tp) return Err("over by " + (c - tp))
	return Ok(c)
}
export function choose(Array plans, integer tp) -> Result {
	var best = null
	for (var p in plans) {
		var c = budget(p, tp)?
		if (best == null || p.better(best)) best = p
	}
	return Ok(best)
}
"#;
    const MAIN: &str = r#"import { Vec, sum } from "geo"
import { Plan, choose, budget } from "plan"
function first(Array xs) -> Option { return count(xs) > 0 ? Some(xs[0]) : None }
var steps = [new Vec(1, 2), new Vec(-3, 1), new Vec(0, 4)]
var [far, near] = [sum(steps, Vec.zero()), Vec.zero()]
var hits = [Strike("e" + i, d) for i in [1, 2] for d in [10, 25] if d > i * 10]
var plans = [new Plan([Move(far), Strike("e1", 30)]), new Plan(hits), new Plan([Rest])]
Plan chosen = choose(plans, 20).unwrapOr(null)
var tooMuch = choose(plans, 3).unwrapErr()
var words = plans |> count
var labels = [a.describe() for a in chosen.actions]
var head = first(labels).map((string s) => s.length()).unwrapOr(-1)
var none = first([]).isNone()
return [far.string(), near < far, count(hits), words, labels, tooMuch, head, none, [p.cost() for p in plans]]
"#;
    for optimize in [false, true] {
        runs_to(
            &[("main.lsx", MAIN), ("geo", GEO), ("plan", PLAN)],
            &CompileOptions {
                optimize,
                ..CompileOptions::default()
            },
            r#"["(-2, 7)", true, 2, 3, ["strike e1 for 25", "strike e2 for 25"], "over by 9", 16, true, [12, 6, 0]]"#,
        );
    }
}

#[test]
fn v5_methods_lowered_for_v4_by_type() {
    let c = runs_to(
        &[(
            "main.lsx",
            "var f = (string s) => s.length()\nfunction g(Array<integer> xs) { xs.push(4); return xs.count() }\nvar u = [1, 2]\nreturn [f(\"ab\"), g([1]), u.count(), (2.5).floor()]",
        )],
        &CompileOptions::default(),
        "[2, 2, 2, 2]",
    );
    let v4 = &c.outputs[0].text;
    assert!(
        v4.contains("length(s)") && v4.contains("push(xs, 4)") && v4.contains("count(u)"),
        "{v4}"
    );
    // A library method on a value of unknown type: v4 has no method form.
    let e = build(
        &[(
            "main.lsx",
            "function h(x) { return x.length() }\nreturn h(\"a\")",
        )],
        &CompileOptions::default(),
    )
    .errors;
    assert!(
        e[0].message.contains("type of this value is not known"),
        "{e:?}"
    );
    // A class's own method of that name: left alone.
    runs_to(
        &[(
            "main.lsx",
            "class Bag { length() { return 7 } }\nfunction h(x) { return x.length() }\nreturn h(new Bag())",
        )],
        &CompileOptions::default(),
        "7",
    );
}

/// Matches of more than 64 arms: the official compiler refuses ternaries nested deeper than
/// 64 (`CODE_TOO_LARGE`, checked on the Java generator); integer keys (enum constants,
/// variant tags) become a tree of comparisons, other keys an error.
#[test]
fn long_matches_within_the_ternary_limit() {
    let n = 150;
    let ks: Vec<String> = (0..n).map(|i| format!("K{i}")).collect();
    let arms: Vec<String> = (0..n)
        .step_by(2)
        .map(|i| format!("K{i} -> {}", i * 3))
        .collect();
    let plain = format!(
        "enum K {{ {} }}\nfunction g(K e) {{ return match (e) {{ {}, K1, K3 -> -1, _ -> -2 }} }}\nreturn [g(K.K148), g(K.K0), g(K.K3), g(K.K149), g(K.K77), g(K.K76)]",
        ks.join(", "),
        arms.join(", ")
    );
    let vs: Vec<String> = (0..n).map(|i| format!("V{i}(x)")).collect();
    let arms: Vec<String> = (0..n).map(|i| format!("V{i}(x) -> x + {i}")).collect();
    let payload = format!(
        "enum E {{ {} }}\nfunction f(E e) {{ return match (e) {{ {} }} }}\nreturn [f(V149(1)), f(V0(1)), f(V75(2)), f(V100(0))]",
        vs.join(", "),
        arms.join(", ")
    );
    for (src, want) in [
        (&plain, "[444, 0, -1, -2, -2, 228]"),
        (&payload, "[150, 1, 77, 100]"),
    ] {
        for optimize in [false, true] {
            let c = runs_to(
                &[("main.lsx", src)],
                &CompileOptions {
                    optimize,
                    ..CompileOptions::default()
                },
                want,
            );
            for out in &c.outputs {
                let p = parse(&out.text, &ParseOptions::new(out.version));
                let d = leekscript_analysis::analyze(&p, &out.text).diagnostics;
                assert!(
                    !d.iter().any(|d| d.code.name() == "CODE_TOO_LARGE"),
                    "{}",
                    out.text
                );
            }
        }
    }
    let arms: Vec<String> = (0..70).map(|i| format!("\"s{i}\" -> {i}")).collect();
    let e = build(
        &[(
            "main.lsx",
            &format!(
                "var s = \"s3\"\nreturn match (s) {{ {}, _ -> -1 }}",
                arms.join(", ")
            ),
        )],
        // Optimised, a `return match` is a switch.
        &CompileOptions {
            optimize: false,
            ..CompileOptions::default()
        },
    )
    .errors;
    assert!(e[0].message.contains("70 arms"), "{e:?}");
}

/// The estimated size of each Java method, and string literals past the official limit.
#[test]
fn java_method_sizes() {
    let ints: Vec<String> = (0..5000).map(|i| (i % 97).to_string()).collect();
    let src = format!(
        "function table() {{ return [{}] }}\nreturn count(table())",
        ints.join(", ")
    );
    let c = runs_to(
        &[("main.lsx", &src)],
        &CompileOptions {
            optimize: false,
            ..CompileOptions::default()
        },
        "5000",
    );
    let m = &c.outputs[0].methods[0];
    assert_eq!(m.name, "table");
    // 5 500 integers fit in one method, 6 000 do not (Java generator).
    assert!(
        m.bytes > leekscript_lsx::size::WARN && m.bytes < leekscript_lsx::size::LIMIT,
        "{m:?}"
    );
    let src = format!("var s = \"{}\"\nreturn length(s)", "a".repeat(65_535));
    let e = build(&[("main.lsx", &src)], &CompileOptions::default()).errors;
    assert!(e[0].message.contains("65534 bytes"), "{e:?}");
}

#[test]
fn value_classes() {
    let src = r#"
@value class CellSet {
	big_integer bits
	static EMPTY = new CellSet(0)
	has(integer c) { return testBit(bits, c) }
	add(integer c) { bits = setBit(bits, c, true) }
	addTwo(integer a, integer b) { add(a); this.add(b) }
	size() { return bitCount(bits) }
	@operator("|") CellSet union(CellSet o) { return new CellSet(bits | o.bits) }
}
@value class Cell {
	integer id
	x() { return id * 2 }
	Cell next() { return new Cell(id + 1) }
}
function grow(CellSet s, integer n) -> CellSet {
	for (var i = 0; i < n; i++) s.add(i * 100)
	return s
}
CellSet a = CellSet.EMPTY
a.add(600)
a.addTwo(3, 7)
var b = grow(CellSet.EMPTY, 7)
var u = a | b
var c = new Cell(4)
var cs = [new Cell(1), c.next()]
var t = 0
for (var x in cs) t += x.next().x()
return [a.has(600), a.has(3), a.has(5), u.size(), u.bits == (a.bits | b.bits), c.next().next().x(), t, u.has(600) && u.has(500)]
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[true, true, false, 9, true, 12, 16, true]",
    );
    let v4 = &c.outputs[0].text;
    // No objects: the values are their fields, typed; the small methods inlined.
    assert!(!v4.contains("new ") && !v4.contains("class Cell "), "{v4}");
    assert!(v4.contains("big_integer u = (a | b);"), "{v4}");
    assert!(v4.contains("a = setBit(a, 600, true);"), "{v4}");
    assert!(v4.contains("a = CellSet_addTwo(a, 3, 7);"), "{v4}");
}

#[test]
fn value_class_errors() {
    let cases = [
        (
            "@value class A { integer x\n integer y = 2 }\nreturn 1",
            "without initialiser",
        ),
        (
            "@value class A { integer x\n constructor() {} }\nreturn 1",
            "no constructor",
        ),
        (
            "@value class A { integer x }\nclass B extends A {}\nreturn 1",
            "cannot extend",
        ),
        (
            "@value class A { integer x\n inc() { x++ } }\nA a = new A(1)\nreturn a.inc()",
            "call it as a statement",
        ),
        (
            "@value class A { integer x\n inc() { x++ } }\nArray<A> l = [new A(1)]\nl[count(l) - 1].inc()\nreturn 1",
            "receiver must be",
        ),
        (
            "@value class A { integer x\n inc() { x++\n return 2 } }\nreturn 1",
            "cannot return one",
        ),
        (
            "@value class A { integer x\n get() { return x } }\nfunction f(a) { return a.get() }\nreturn f(new A(1))",
            "not known",
        ),
        (
            "@value class A { integer x }\nclass B { integer x }\nfunction f(A a) { var y = a\n integer z = y\n return z.x }\nreturn f(new A(1))",
            "whose type was not known",
        ),
    ];
    for (src, want) in cases {
        let c = build(&[("main.lsx", src)], &CompileOptions::default());
        let errors: Vec<String> = c.errors.iter().map(|e| e.message.clone()).collect();
        assert!(errors.iter().any(|e| e.contains(want)), "{src}: {errors:?}");
    }
}

#[test]
fn comptime_typed_tables() {
    let src = r#"
@comptime function masks() {
    var a = []
    for (var i = 0; i < 3; i++) { push(a, 1L << (i * 300)) }
    return a
}
@comptime global Array<big_integer> M = masks()
@comptime global B = 1L << 601
return [bitCount(M[0] | M[2]), bitCount(B | M[1]), testBit(M[2] >> 590, 10)]
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[2, 2, true]",
    );
    let v4 = &c.outputs[0].text;
    // Typed (v4 computes big-integer `|` on typed values only); the big scalar a field.
    assert!(
        v4.contains("static final Array<big_integer> M = [1L, "),
        "{v4}"
    );
    assert!(v4.contains("static final big_integer B = "), "{v4}");
}

#[test]
fn value_class_chains() {
    let src = r#"
@comptime global big_integer ALL = (1L << 10) - 1
@comptime global Array<big_integer> UNUSED = [1L << 100, 1L << 200]
@value class Bits {
    big_integer b
    size() { return bitCount(b) }
    Bits minus(Bits o) { return new Bits(b & ~o.b) }
}
class Holder {
    Bits bits
    constructor(Bits bits) { this.bits = bits }
}
function make() -> Holder { return new Holder(new Bits(5L)) }
var h = make()
var rest = new Bits(ALL).minus(h.bits)
return [h.bits.size(), rest.size()]
"#;
    let c = runs_to(&[("main.lsx", src)], &CompileOptions::default(), "[2, 8]");
    let v4 = &c.outputs[0].text;
    assert!(!v4.contains("new (") && !v4.contains("UNUSED"), "{v4}");
}

#[test]
fn properties() {
    let src = r#"
class Unit {
	integer life = 100
	integer maxLife = 150
	set life(integer v) { life = v < 0 ? 0 : v > maxLife ? maxLife : v }
	get boolean alive() { return life > 0 }
	static get integer LIMIT() { return 8 }
	@packed("pos", 10) integer cell = 306
	@packed("pos", 6) integer mp = 3
	heal(integer n) { life += n }
	boolean full() { return life == maxLife && alive }
}
@value class Pos {
	@packed("v", 6) integer x
	@packed("v", 6) integer y
	integer sum() { return x + y }
}
var u = new Unit()
u.life -= 30
var a = u.life
u.heal(500)
var b = u.full()
u.life = -5
var c = [u.alive, u.life]
u.mp = 4
u.cell += 1
u.mp++
Pos p = new Pos(0)
p.x = 5
p.y = 9
p.y += 1
return [a, b, c, Unit.LIMIT, u.cell, u.mp, u.pos, p.x, p.y, p.sum(), p]
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[70, true, [false, 0], 8, 307, 5, 5427, 5, 10, 15, 645]",
    );
    let v4 = &c.outputs[0].text;
    // Packed: one storage field, pre-negated masks; the @value class is an integer.
    assert!(v4.contains("integer pos = 3378;"), "{v4}");
    // The setters are statements: inlined where called as one.
    assert!(
        v4.contains("u.pos = (u.pos & -64513) | 4096;") && !v4.contains("u.set_pos"),
        "{v4}"
    );
    assert!(
        v4.contains("integer p = 0;") && v4.contains("p = (p & -64) | 5;"),
        "{v4}"
    );
}

#[test]
fn property_errors() {
    let cases = [
        (
            "class A { get integer x() { return 1 } }\nvar a = new A()\na.x = 2\nreturn 1",
            "no setter",
        ),
        (
            "class A { integer y\n set x(v) { y = v } }\nvar a = new A()\nreturn a.x",
            "no getter",
        ),
        (
            "class A { integer x\n set x(v) { x = v } }\nvar a = new A()\nreturn a.x = 3",
            "is a statement",
        ),
        (
            "class A { get x(v) { return 1 } }\nreturn 1",
            "no parameters",
        ),
        ("class A { set x(a, b) { } }\nreturn 1", "one parameter"),
        (
            "class A { x() {}\n get x() { return 1 } }\nreturn 1",
            "both a method and a property",
        ),
        (
            "class A { @packed(\"s\", 40) integer a\n @packed(\"s\", 40) integer b }\nreturn 1",
            "more than 64 bits",
        ),
        (
            "class A { @packed(\"s\", 4) integer a = 16 }\nreturn 1",
            "fits",
        ),
    ];
    for (src, want) in cases {
        let c = build(&[("main.lsx", src)], &CompileOptions::default());
        let errors: Vec<String> = c.errors.iter().map(|e| e.message.clone()).collect();
        assert!(errors.iter().any(|e| e.contains(want)), "{src}: {errors:?}");
    }
}

#[test]
fn profile_build_keeps_results() {
    let src = r#"
class A {
    integer n = 0
    add(integer k) { n += k; if (n > 100) return; n++ }
}
@profile function f(integer x) {
    var y = x * 2
    if (y > 10) return y - 1
    return y + 1
}
var a = new A()
for (var i = 0; i < 5; i++) a.add(f(i))
return [a.n, f(7)]
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions {
            profile: true,
            ..CompileOptions::default()
        },
        "[30, 13]",
    );
    let v4 = &c.outputs[0].text;
    assert!(
        v4.contains("__lsxPReport()") && v4.contains("\"f\tmain.lsx:7\""),
        "{v4}"
    );
}

#[test]
fn inferred_local_types() {
    let src = r#"
class P {
	integer x
	constructor(integer x) { this.x = x }
	integer get() { return x * 2 }
}
function maybe(k) { return k > 0 ? new P(k) : null }
var p = new P(3)
var q = maybe(1)
var b = 1L << 70
var m = b | 5
m |= 2
var n = 5
@unused var u = new P(1)
var w = new P(0)
for (w in [new P(4)]) {}
var s = []
var i = 's'
for (i = []; count(i) < 2; push(i, 1)) {}
return [p.get(), q.get(), m == ((1L << 70) | 7), n, u.x, w.x, i]
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[6, 2, true, 5, 1, 4, [1, 1]]",
    );
    for o in &c.outputs {
        let t = &o.text;
        assert!(
            t.contains("P p = new P(3);")
                && t.contains("P? q = ")
                && t.contains("big_integer b = ")
                && t.contains("big_integer m = ")
                && t.contains("var n = 5;")
                && t.contains("@unused var u")
                && t.contains("var w = ")
                && t.contains("var i = ")
                && t.contains("p.x << 1"),
            "{t}"
        );
    }
}

#[test]
fn push_loops_become_fill() {
    let src = r#"
var a = []
for (var i = 0; i < 300; i++) push(a, -1)
var b = []
for (var i = 0; i < 10; ++i) { b += "x" }
var c = []
for (var i = 0; i < 9; i++) push(c, [])
var d = [7]
for (var i = 0; i < 9; i++) push(d, 0)
push(c[0], 1)
return [count(a), a[299], count(b), b[9], c[0], c[8], count(c), d]
"#;
    let expected = r#"[300, -1, 10, "x", [1], [], 9, [7, 0, 0, 0, 0, 0, 0, 0, 0, 0]]"#;
    let plain = runs_to(
        &[("main.lsx", src)],
        &CompileOptions {
            optimize: false,
            ..CompileOptions::default()
        },
        expected,
    );
    let c = runs_to(&[("main.lsx", src)], &CompileOptions::default(), expected);
    for (o, p) in c.outputs.iter().zip(&plain.outputs) {
        assert_eq!(o.stats.patterns, 2, "{}", o.text);
        assert!(
            o.text.contains("fill(a, -1, 300);")
                && o.text.contains("push(c, [])")
                && o.text.contains("push(d, 0)"),
            "{}",
            o.text
        );
        let ops = |t: &str| {
            run(
                t,
                &RunOptions {
                    version: o.version,
                    ..RunOptions::default()
                },
            )
            .ops
        };
        assert!(
            ops(&o.text) + 1000 < ops(&p.text),
            "{} vs {}",
            ops(&o.text),
            ops(&p.text)
        );
    }
}

#[test]
fn automatic_value_classes() {
    let src = r#"
class Cell {
	integer id
	constructor(integer id) { this.id = id }
	integer x() { return id % 18 }
	Cell next() { return new Cell(id + 1) }
}
class Shared {
	integer v
	constructor(integer v) { this.v = v }
}
class Mutable {
	integer v
	constructor(integer v) { this.v = v }
	bump() { v++ }
}
class Shown {
	integer v
	constructor(integer v) { this.v = v }
}
function far(Cell c) -> integer { return c.next().x() }
Cell c = new Cell(20)
Array<Cell> cs = [c, c.next()]
push(cs, new Cell(3))
var total = 0
for (var d in cs) total += d.x()
Cell? none = null
var s = new Shared(1)
var t = new Shared(1)
var m = new Mutable(1)
m.bump()
var shown = new Shown(5)
debug(shown)
return [far(c), total, count(cs), none == null, s == t, m.v, shown.v]
"#;
    let expected = "[3, 8, 3, true, false, 2, 5]";
    let plain = runs_to(
        &[("main.lsx", src)],
        &CompileOptions {
            optimize: false,
            ..CompileOptions::default()
        },
        expected,
    );
    let c = runs_to(&[("main.lsx", src)], &CompileOptions::default(), expected);
    for (o, p) in c.outputs.iter().zip(&plain.outputs) {
        let t = &o.text;
        assert!(
            !t.contains("class Cell")
                && t.contains("class Shared")
                && t.contains("class Mutable")
                && t.contains("class Shown"),
            "{t}"
        );
        let ops = |t: &str| {
            run(
                t,
                &RunOptions {
                    version: o.version,
                    ..RunOptions::default()
                },
            )
            .ops
        };
        assert!(ops(t) < ops(&p.text), "{} vs {}", ops(t), ops(&p.text));
    }
}

#[test]
fn automatic_build_time_evaluation() {
    let src = r#"
function squares(integer n) -> Array<integer> {
	var out = []
	for (var i = 0; i < n; i++) push(out, i * i)
	return out
}
function cube(integer x) -> integer { return x * x * x }
function pair(x) { return [x, x] }
global SQ = squares(300)
global BUF = [0, 0]
global R = rand() < 2
global W = split('ab', '')
BUF[0] = 4
var p = pair(1)
push(p, 9)
var q = pair(1)
return [SQ[17], count(SQ), cube(3), BUF[0], R, count(q)]
"#;
    let expected = "[289, 300, 27, 4, true, 2]";
    let plain = runs_to(
        &[("main.lsx", src)],
        &CompileOptions {
            optimize: false,
            ..CompileOptions::default()
        },
        expected,
    );
    let c = runs_to(&[("main.lsx", src)], &CompileOptions::default(), expected);
    for (o, p) in c.outputs.iter().zip(&plain.outputs) {
        let t = &o.text;
        assert!(
            t.contains("Lsx.SQ")
                && t.contains("Lsx.__lsxC")
                // Written (a buffer), random, different in v4 and v5; a new array per call.
                && t.contains("global BUF_0")
                && t.contains("global R")
                && t.contains("global W")
                && t.contains("var q = [1, 1];"),
            "{t}"
        );
        let ops = |t: &str| {
            run(
                t,
                &RunOptions {
                    version: o.version,
                    ..RunOptions::default()
                },
            )
            .ops
        };
        assert!(
            ops(t) + 1000 < ops(&p.text),
            "{} vs {}",
            ops(t),
            ops(&p.text)
        );
    }
}

#[test]
fn multi_field_value_classes() {
    let src = r#"
@value class Bits {
	integer lo
	integer hi
	static final W = 64
	Bits union(Bits o) { return new Bits(lo | o.lo, hi | o.hi) }
	Bits shifted() { return new Bits(lo << 1, (hi << 1) | ((lo >> 63) & 1)) }
	boolean has(integer i) { return i < W ? ((lo >> i) & 1) == 1 : ((hi >> (i - W)) & 1) == 1 }
	integer size() { return bitCount(lo) + bitCount(hi) }
	Bits twice() { return union(shifted()) }
}
function single(integer i) -> Bits {
	if (i < 64) return new Bits(1 << i, 0)
	return new Bits(0, 1 << (i - 64))
}
function grow(Bits b, integer k) -> Bits {
	Bits s = b
	for (var j = 0; j < k; j++) {
		Bits t = s.shifted()
		s = s.union(t)
	}
	return s
}
Bits a = single(62)
var b = grow(a, 3)
Bits c = new Bits(b.hi, b.lo)
c = new Bits(c.hi, c.lo)
c.lo = c.lo | 4
var d = single(70).union(new Bits(1, 0))
return [b.size(), b.has(62), b.has(65), b.has(66), c.has(2), c.size(), Bits.W, d.has(70), d.has(0)]
"#;
    let expected = "[4, true, true, false, true, 5, 64, true, true]";
    for optimize in [false, true] {
        let c = runs_to(
            &[("main.lsx", src)],
            &CompileOptions {
                optimize,
                ..CompileOptions::default()
            },
            expected,
        );
        let t = &c.outputs[0].text;
        assert!(
            t.contains("integer a__lo") && !t.contains("new Bits") && t.contains("Bits_union("),
            "{t}"
        );
    }
}

#[test]
fn multi_field_value_class_errors() {
    for (src, message) in [
        (
            "@value class P { integer a\n integer b }\nP p = new P(1, 2)\ndebug(p)",
            "used through its fields",
        ),
        (
            "@value class P { integer a\n integer b\n set(integer v) { a = v } }\nP p = new P(1, 2)\np.set(3)",
            "assign",
        ),
        (
            "@value class P { integer a\n integer b }\nvar xs = [new P(1, 2)]",
            "out of place",
        ),
        (
            "@value class P { integer a\n integer b }\nfunction f() -> P { return new P(1, 2) }\nvar x = f().a",
            "read it from a variable",
        ),
    ] {
        let c = build(&[("main.lsx", src)], &CompileOptions::default());
        let errors: Vec<String> = c.errors.iter().map(|e| c.render(e)).collect();
        assert!(
            errors.iter().any(|e| e.contains(message)),
            "{src}\n{errors:?}"
        );
    }
}

#[test]
fn destructuring_temporaries_forwarded() {
    let src = r#"
var a = 1
var b = 2
var c = 3
for (var i = 0; i < 3; i++) {
	[a, b, c] = [b, c + a, a]
}
var [x, y] = [a * 10, b]
return [a, b, c, x, y]
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[3, 6, 4, 30, 6]",
    );
    let t = &c.outputs[0].text;
    assert!(c.outputs[0].stats.forwarded >= 2, "{t}");
}

#[test]
fn arrays_split_with_bitwise_updates_and_types() {
    let src = r#"
global W = [0, 0, 0]
global Array<integer> T = [1, 2, 3]
@inline function twice(s) { return s | (s << 1) }
function f(integer x) {
	W[0] = x
	W[1] |= twice(W[0]) & 12
	W[2] ^= W[1] >> 1
	T[0] = x
	T[1] = x * 2
	return W[0] + W[1] + W[2] + T[0] + T[1] + T[2]
}
return f(count([1, 2, 3]))
"#;
    let c = runs_to(&[("main.lsx", src)], &CompileOptions::default(), "21");
    let t = &c.outputs[0].text;
    assert!(
        t.contains("global W_0") && t.contains("global integer T_0") && !t.contains("twice"),
        "{t}"
    );
}

#[test]
fn automatic_comptime_matches_each_target() {
    // v4: a v5 method is lowered before the build-time run, and `m | (1L << id)` with an
    // untyped `m` keeps the big integer's bits (oracle).
    let src = r#"
function t() {
	Array<integer> a = []
	a.fill(-1, 3)
	return a
}
global A = t()
function g() {
	var m = 0L
	for (var id = 0; id < 70; id++) m = m | (1L << id)
	return m
}
global G = g()
return [A, G]
"#;
    for t in [4, 5] {
        let o = CompileOptions {
            targets: vec![Version::from_number(t).unwrap()],
            ..CompileOptions::default()
        };
        let c = runs_to(
            &[("main.lsx", src)],
            &o,
            "[[-1, -1, -1], 1180591620...7411303423]",
        );
        let text = &c.outputs[0].text;
        assert!(text.contains("static final A = [-1, -1, -1]"), "{text}");
    }
}

#[test]
fn tidy_output() {
    let src = r#"
// Sums the doubled values.
function f(Array<integer> xs) {
	var t = 0
	for (var i in unroll(0, 3)) {
		var s = xs[i] * 2
		t += s * s
	}
	return t
}

// Section comment.

/* Block. */
function g(integer x) {
	if (x > 0) {
		var s = 1
		return s
	}
	return 0
}
var n = [2, -1]
return [f([1, 2, 3]), g(n[0]), g(n[1])]
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[56, 1, 0]",
    );
    let t = &c.outputs[0].text;
    assert!(!t.contains("if (true)"), "{t}");
    assert!(
        t.contains("var s = xs[0] * 2;")
            && t.contains("var s2 = xs[1] * 2;")
            && t.contains("t += s3 * s3;"),
        "{t}"
    );
    assert!(
        t.contains("// Sums the doubled values.\nfunction f(")
            && t.contains("// Section comment.\n\n/* Block. */\nfunction g("),
        "{t}"
    );
    let options = CompileOptions {
        comments: false,
        ..CompileOptions::default()
    };
    let c = runs_to(&[("main.lsx", src)], &options, "[56, 1, 0]");
    assert!(!c.outputs[0].text.contains("//"));
}

#[test]
fn block_inline_functions() {
    let src = r#"
global LOG = []
@inline function bump(x, by) {
	var t = by * 2
	x += t
}
@inline function grow(layer, n) {
	for (var i in unroll(0, 3)) layer[i] |= layer[i] << n
	bump(layer[3], n)
}
function next() { push(LOG, 1); return 1 }
function f() {
	var a = [1, 2, 4, 0]
	var t = 5
	var k = 0
	grow(a, next())
	bump(k, t)
	bump(t, 1)
	return [a, k, t, count(LOG)]
}
return f()
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[[3, 6, 12, 2], 10, 7, 1]",
    );
    let t = &c.outputs[0].text;
    assert!(!t.contains("grow") && !t.contains("bump"), "{t}");
    let errors = [
        (
            "@inline function g(x) { x++ }\nfunction f() { g(1) }\nreturn 1",
            "must be a variable",
        ),
        (
            "@inline function g(x) { return }\nfunction f() { g(1) }\nreturn 1",
            "returns nothing",
        ),
        (
            "@inline function g(x) { var y = x }\nreturn g(1)",
            "as a statement only",
        ),
        (
            "global G = 1\n@inline function g() { G++ }\nfunction f() { var G = 2\n g() }\nreturn 1",
            "would hide",
        ),
    ];
    for (src, want) in errors {
        let c = build(&[("main.lsx", src)], &CompileOptions::default());
        let msgs: Vec<String> = c.errors.iter().map(|e| c.render(e)).collect();
        assert!(msgs.iter().any(|m| m.contains(want)), "{src}: {msgs:?}");
    }
}

#[test]
fn block_inline_struct_methods() {
    let src = r#"
@value class Square {
	Array<integer> rows
	integer even
	integer odd
	@inline widen(x) {
		if (x & 1) odd |= 1 << x
		else even |= 1 << x
		rows[x % 3] |= 1 << x
	}
	integer all() { return even | odd }
}
function f(integer n) {
	Square q = new Square([0, 0, 0], 0, 0)
	q.widen(n)
	q.widen(n + 1)
	return [q.rows, q.even, q.odd, q.all()]
}
return f(count([1, 2, 3]))
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[[8, 16, 0], 16, 8, 24]",
    );
    let t = &c.outputs[0].text;
    assert!(!t.contains("widen"), "{t}");
}

#[test]
fn bodiless_accessors() {
    let src = r#"
class Unit {
	integer life = 100
	integer maxLife = 150
	get life
	set life(v) { life = v < 0 ? 0 : v > maxLife ? maxLife : v }
	get boolean alive() { return life > 0 }
	set maxLife
}
var u = new Unit()
u.life += 80
u.maxLife = 160
var a = u.life
u.life = -5
return [a, u.life, u.alive, u.maxLife]
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[150, 0, false, 160]",
    );
    let t = &c.outputs[0].text;
    assert!(!t.contains("get_life") && !t.contains("set_maxLife"), "{t}");
    let errors = [
        ("class A { get x }\nreturn 1", "no field x"),
        (
            "class A { integer x\n get x\n get integer x() { return 1 } }\nreturn 1",
            "two getters",
        ),
        (
            "class A { integer x\n set integer x }\nreturn 1",
            "the property's name only",
        ),
    ];
    for (src, want) in errors {
        let c = build(&[("main.lsx", src)], &CompileOptions::default());
        let msgs: Vec<String> = c.errors.iter().map(|e| c.render(e)).collect();
        assert!(msgs.iter().any(|m| m.contains(want)), "{src}: {msgs:?}");
    }
}

#[test]
fn block_inline_callbacks() {
    // A function or `null` given for a callback parameter: the test is decided at build time.
    let src = r#"
global OUT = []
@inline function each(x, then) {
	push(OUT, x)
	if (then != null) then(x)
}
function twice(x) { push(OUT, 2 * x) }
function f(integer n) {
	each(n, twice)
	each(n + 1, null)
	return OUT
}
return f(count([1, 2, 3]))
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[3, 6, 4]",
    );
    let t = &c.outputs[0].text;
    assert!(!t.contains("null"), "{t}");
}

#[test]
fn locals_sunk_and_forwarded() {
    let src = r#"
global G = 1
function bump() { G++ }
function f(Array<integer> xs, integer n) {
	var a = 0, b = 0
	a = n * 2
	b = a + 1
	var u = n + 3
	var v = xs[0]
	var w = G
	bump()
	var z = 0 + 12 * n
	var keep = n
	while (keep < 10) keep += u
	return [a, b, v, w, keep, z + 0]
}
return f([7], count([1, 2]))
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[4, 5, 7, 1, 12, 24]",
    );
    let t = &c.outputs[0].text;
    // Sunk; forwarded where nothing in between changes the value; not into a loop; global
    // read across a call kept; identities on integers gone.
    assert!(t.contains("var a = n << 1;") && !t.contains("var b"), "{t}");
    assert!(
        t.contains("var u = n + 3;") && t.contains("var w = G;"),
        "{t}"
    );
    // `xs[0]` reads an element: not moved across the call.
    assert!(
        t.contains("var v = xs[0];") && t.contains("[a, a + 1, v, w, keep, 12 * n]"),
        "{t}"
    );
    // A local whose Java variable masks a field (v4 `u_x`) stays.
    let src = r#"
class A {
	u_x = 5
	m() {
		var x = 2
		u_x += 3
		this.u_x++
		return [x, this.u_x]
	}
}
return new A().m()
"#;
    let c = build(&[("main.lsx", src)], &CompileOptions::default());
    assert!(
        c.outputs[0].text.contains("var x = 2;"),
        "{}",
        c.outputs[0].text
    );
}

#[test]
fn zero_cost_objects() {
    // A hop object (a value class over its radius) whose methods read build-time tables, a
    // struct it builds, block methods with a result: no object, no table built at run time.
    let src = r#"
function band(r) {
	return [u + r for u in [0..9]]
}

@value class Span {
	integer lo
	integer hi
	@inline widen() {
		lo--
		hi++
	}
}

@value class Hop {
	integer r
	@inline Span span(integer u) {
		return new Span(u - r, u + r)
	}
	// Whether one of `xs` is the band's value at u.
	@inline meets(xs, u) {
		var hit = false
		for (var i in unroll(0, 3)) hit = hit || xs[i] == band(r)[u]
		return hit
	}
}

global Hop NEAR = new Hop(1)
global Hop FAR = new Hop(5)
global XS = [3, 9, 12]

@inline function both(Hop a, Hop b, u) {
	var x = a.meets(XS, u)
	var y = b.meets(XS, u)
	return x && y
}

function far(integer u) -> boolean {
	return FAR.meets(XS, u)
}

var u = count([1, 2])
Span s = NEAR.span(u)
s.widen()
var t = both(NEAR, FAR, 2)
var f
f = far(4)
var m = NEAR.meets(XS, u)
return [s.lo, s.hi, m ? 1 : 0, t, f]
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[0, 4, 1, false, true]",
    );
    let t = &c.outputs[0].text;
    assert!(
        !t.contains("new ") && !t.contains("Hop") && !t.contains("Span_"),
        "{t}"
    );
    // The bands of radius 1 and 5: build-time tables, each once, named after their call.
    assert!(
        t.contains("static final band_1 = [") && t.contains("static final band_5 = ["),
        "{t}"
    );
    assert_eq!(t.matches("static final band_1").count(), 1, "{t}");
    assert!(!t.contains("function band"), "{t}");
    // The struct's variables, from the construction the method makes.
    assert!(t.contains("integer s__lo = u - 1;"), "{t}");

    // A block function used for a value must return one.
    let bad = r#"
@inline function fill(a) {
	a[0] = 1
}
var a = [0]
var x = fill(a)
return x
"#;
    let c = build(&[("main.lsx", bad)], &CompileOptions::default());
    let errors: Vec<String> = c.errors.iter().map(|e| e.message.clone()).collect();
    assert!(
        errors
            .iter()
            .any(|e| e.contains("the body returns nothing")),
        "{errors:?}"
    );
}

#[test]
fn range_getters_tabulated() {
    // A cell whose id has a known range: the getters dearer than a table read become
    // build-time tables (also one built on others, one reading a build-time global); a cheap
    // one, one returning a container, one reading a run-time global stay formulas.
    let src = r#"
global G = count([1, 2, 3])
global H = [rand() < 2 ? 1 : 0]
@value class Cell {
	@range(613) integer id
	get row() { return (id \ 35) * 2 + (id % 35 >= 18 ? 1 : 0) }
	get place() {
		var r = id % 35
		return r < 18 ? r : r - 18
	}
	get twice() { return id * 2 }
	get key() { return row * 100 + place }
	get pair() { return [id \ 35, id % 35] }
	get shifted() { return (id + G) % 7 }
	get live() { return (id + H[0]) % 7 }
}
var c = new Cell(count([1, 2]) + 40)
var p = c.pair
push(p, 9)
return [c.row, c.place, c.twice, c.key, p, c.pair, c.shifted, c.live]
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[2, 7, 84, 207, [1, 7, 9], [1, 7], 3, 1]",
    );
    let t = &c.outputs[0].text;
    for table in ["Cell_row", "Cell_place", "Cell_key", "Cell_shifted"] {
        assert!(
            t.contains(&format!("static final {table} = [")),
            "{table}: {t}"
        );
        assert!(t.contains(&format!("Lsx.{table}[c]")), "{table}: {t}");
    }
    assert!(
        !t.contains("Cell_twice") && !t.contains("Cell_pair") && !t.contains("Cell_live"),
        "{t}"
    );
    assert!(
        t.contains("c << 1") && t.contains("[c \\ 35, c % 35]"),
        "{t}"
    );

    // The annotation's place and form.
    let bad = r#"
class A { @range(3) integer x }
@value class B { @range(5, 2) integer y }
return 1
"#;
    let c = build(&[("main.lsx", bad)], &CompileOptions::default());
    let errors: Vec<String> = c.errors.iter().map(|e| e.message.clone()).collect();
    assert!(
        errors
            .iter()
            .any(|e| e.contains("on the field of a @value class")),
        "{errors:?}"
    );
    assert!(errors.iter().any(|e| e.contains("lo < hi")), "{errors:?}");
}

#[test]
fn block_calls_in_expressions_and_lambda_arguments() {
    // Block functions called inside conditions, operands, `&&` / `||` / `??` / `?:`, `while`
    // conditions: their bodies run first, in evaluation order, the right side of a
    // short-circuit only when needed (the log). A lambda argument is the code at its calls.
    let src = r#"
global LOG = []
@inline function f(x) {
	push(LOG, x)
	var y = x * 2
	return y
}
@inline function g(x) {
	push(LOG, -x)
	var z = x > 2
	return z
}
@inline function apply(p, a, b) {
	var r = p(a, b)
	return r
}
@inline function each(xs, then) {
	for (var x in xs) {
		if (then != null) then(x)
	}
}
function plain(a) { return a + 100 }
function main() {
	var out = []
	var k = 3
	if (g(1) || g(k)) push(out, "a")
	if (g(1) && g(k)) push(out, "b")
	else if (f(2) > 3) push(out, "c")
	var v = plain(k) + f(k)
	push(out, v)
	push(out, g(5) ? f(1) : f(2))
	push(out, g(1) ? f(1) : f(2))
	var n = 0
	while (g(n)) n++
	var m = 0
	while (!g(m)) m++
	push(out, m)
	push(out, apply((a, b) -> a * 10 + b, 4, 2))
	push(out, apply((a, b) -> f(a) + b, 4, 2))
	var w = null
	push(out, w ?? f(7))
	push(out, f(1) + f(2) * f(3))
	each([1, 2], (x) -> push(out, x * 100))
	each([1, 2], null)
	return [out, LOG]
}
return main()
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[[\"a\", \"c\", 109, 2, 4, 3, 42, 10, 14, 26, 100, 200], [-1, -3, -1, 2, 3, -5, 1, -1, 2, 0, 0, -1, -2, -3, 4, 7, 1, 2, 3]]",
    );
    let t = &c.outputs[0].text;
    assert!(
        !t.contains("->") && !t.contains("function (") && !t.contains("__lsxB"),
        "{t}"
    );

    // `return a || b` of booleans: no local for the result.
    let or = r#"
@inline function near(x) {
	var y = x * 3
	return y > 10
}
function both(a, b) {
	return near(a) || near(b)
}
var one = count([0])
return [both(one, 2), both(one, 5), both(4, one - 1)]
"#;
    let c = runs_to(
        &[("main.lsx", or)],
        &CompileOptions::default(),
        "[false, true, true]",
    );
    let t = &c.outputs[0].text;
    assert!(t.contains("return true;") && !t.contains("test"), "{t}");

    // What is still refused.
    let bad = r#"
@inline function f(x) {
	var y = x + 1
	return y
}
var a = 0
do { a++ } while (f(a) < 3)
for (var i = 0; i < f(2); i++) {}
var b = 1
b += f(b)
return a
"#;
    let c = build(&[("main.lsx", bad)], &CompileOptions::default());
    let errors: Vec<String> = c.errors.iter().map(|e| e.message.clone()).collect();
    assert!(
        errors.iter().any(|e| e.contains("`do … while`")),
        "{errors:?}"
    );
    assert!(
        errors.iter().any(|e| e.contains("`for` condition")),
        "{errors:?}"
    );
}

#[test]
fn define_names_an_unrolled_range() {
    let src = r#"
@define global WORDS = unroll(0, 4)
function f(a) {
	var s = 0
	for (var i in WORDS) s += a[i] * (i + 1)
	return s
}
return f([1, 2, 3, count([1, 2, 3, 4])])
"#;
    let c = runs_to(&[("main.lsx", src)], &CompileOptions::default(), "30");
    let t = &c.outputs[0].text;
    assert!(
        !t.contains("for ") && !t.contains("WORDS") && t.contains("a[3]"),
        "{t}"
    );
}

#[test]
fn build_time_fields_split_across_classes() {
    // Two tables of 3000 elements: together near the Java method limit, one class each.
    let src = r#"
global Array<integer> A = [i * 2 for i in [0..2999]]
global Array<integer> B = [i * 3 for i in [0..2999]]
var k = count([1, 2, 3])
return [A[k], B[k + 1], count(A) + count(B)]
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[6, 12, 6000]",
    );
    for o in &c.outputs {
        let t = &o.text;
        assert!(
            t.contains("class Lsx {") && t.contains("class Lsx2 {"),
            "{t}"
        );
        assert!(t.contains("Lsx.A[k]") && t.contains("Lsx2.B[k + 1]"), "{t}");
        assert!(
            o.methods
                .iter()
                .all(|m| m.bytes < leekscript_lsx::size::WARN),
            "{:?}",
            o.methods
        );
    }
}

#[test]
fn statement_lambdas_and_block_calls_in_assignments() {
    // A lambda argument with a statement body is its statements where it is called, its
    // parameters renamed with the body's variables. A block function changing nothing but its
    // own variables may be called on the right of `place op= …` (the place a variable or
    // `a[k]`); one writing elsewhere may not. A lambda reading a variable of an expanded body
    // stays where it is (it does not become a function).
    let src = r#"
global G = [0]
@inline function twice(x) {
	var s = x + x
	return s
}
@inline function bump(x) {
	G[0] += x
	return G[0]
}
@inline function onPair(odd, f) {
	if (odd) {
		for (var i in unroll([1, 3])) f(i)
	} else {
		for (var i in unroll([0, 2])) f(i)
	}
}
@inline function fill(a, odd) {
	onPair(odd, (i) -> {
		var s = i * 10
		a[i] = s + odd
	})
}
@inline function add(a, odd) {
	var t = odd + 1
	onPair(odd, (i) -> { a[i] += twice(t) })
}
@inline function howMany(xs, test) {
	var n = 0
	for (var x in xs) if (test(x)) n++
	return n
}
@inline function above(xs, lim) {
	var l2 = lim
	var r = howMany(xs, (x) -> twice(x) > l2)
	return r
}
function main(one) {
	var a = [0, 0, 0, 0]
	fill(a, one)
	fill(a, 1 - one)
	var b = [1, 1, 1, 1]
	var k = one + 1
	b[k] |= twice(4)
	b[0] = twice(k) + 1
	add(b, 1 - one)
	var c = above([1, 2, 3], 3 * one)
	return [a, b, c]
}
return main(count([0]))
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[[0, 11, 20, 31], [7, 1, 11, 1], 2]",
    );
    let t = &c.outputs[0].text;
    assert!(!t.contains("->") && !t.contains("function howMany"), "{t}");

    let bad = r#"
global G = [0]
@inline function bump(x) {
	G[0] += x
	return G[0]
}
var b = [1]
b[0] += bump(2)
return b
"#;
    let c = build(&[("main.lsx", bad)], &CompileOptions::default());
    let errors: Vec<String> = c.errors.iter().map(|e| e.message.clone()).collect();
    assert!(
        errors.iter().any(|e| e.contains("inside an assignment")),
        "{errors:?}"
    );
}

#[test]
fn struct_globals_and_unrolled_build_time_lists() {
    // A global of a multi-field value class is a global per field, shared by the functions.
    // `unroll` loops over a `@comptime` list of lists (reading a literal global), an inner one
    // over an element of the outer one's copy.
    let src = r#"
@value class Sq {
	Array<integer> rows
	integer top
	integer bottom
	@inline widen() {
		top--
		bottom++
	}
	@inline size() { return bottom - top }
}
global Sq S = new Sq([0, 0], 0, 0)
global R = 3
@comptime function groups(i) {
	var out = []
	for (var w = 0; w < R; w++) {
		if (w != i) push(out, [w * 10, [w, i]])
	}
	return out
}
function masks(k) {
	return [k + p for p in [0..3]]
}
function level() {
	S.widen()
}
function sum(a, p) {
	var t = 0
	for (var i in unroll(0, 2)) {
		for (var g in unroll(groups(i))) {
			var x = 0
			for (var w in unroll(g[1])) x |= a[w]
			t += x * masks(g[0])[p]
		}
	}
	return t
}
function main(n) {
	S = new Sq([1, 2], 5, 5)
	for (var k = 0; k < n; k++) level()
	return [S.size(), sum([1, 2, 4], n - 2)]
}
return main(count([1, 2, 3]))
"#;
    // sum, p = 1: i = 0: g [10, [1, 0]] 3 * 11, [20, [2, 0]] 5 * 21; i = 1: [0, [0, 1]] 3 * 1,
    // [20, [2, 1]] 6 * 21: 33 + 105 + 3 + 126 = 267.
    let c = runs_to(&[("main.lsx", src)], &CompileOptions::default(), "[6, 267]");
    let t = &c.outputs[0].text;
    assert!(
        t.contains("S__top") && !t.contains("groups") && !t.contains("for (var g"),
        "{t}"
    );
}

#[test]
fn split_output_includes_one_file_per_module() {
    // v4 split: each module's statements in its own file, the main file including them where
    // their code ran in the bundle; the v5 output stays one bundle.
    let files = [
        (
            "main.lsx",
            r#"import { area, UNIT } from "lib/shapes.lsx"
import { twice } from "lib/math.lsx"
var log = [UNIT]
return [area(count(log) + 2), twice(UNIT), log]
"#,
        ),
        (
            "lib/shapes.lsx",
            r#"import { twice } from "math.lsx"
export global UNIT = twice(count([1, 2]) + 1)
export function area(s) { return s * s + UNIT }
"#,
        ),
        (
            "lib/math.lsx",
            r#"export function twice(x) { return x + x }
"#,
        ),
    ];
    let options = CompileOptions {
        split: true,
        ..CompileOptions::default()
    };
    let c = build(&files, &options);
    let errors: Vec<String> = c.errors.iter().map(|e| c.render(e)).collect();
    assert!(errors.is_empty(), "{errors:?}");
    let v4 = &c.outputs[0];
    let v5 = &c.outputs[1];
    assert!(v5.parts.is_empty());
    let r5 = run(
        &v5.text,
        &RunOptions {
            version: Version::V5,
            ..RunOptions::default()
        },
    );
    assert_eq!(r5.result.as_deref(), Some("[15, 12, [6]]"), "{}", v5.text);
    let paths: Vec<&str> = v4.parts.iter().map(|p| p.path.as_str()).collect();
    assert_eq!(paths, ["lib/shapes.v4.leek"], "{}", v4.text);
    assert!(
        v4.text.contains("include(\"lib/shapes.v4.leek\")")
            && v4.text.contains("class Lsx")
            && !v4.text.contains("function area")
            && v4.parts[0].text.contains("function area"),
        "{}",
        v4.text
    );
    // `include` is textual: the files spliced at their includes run as the bundle does.
    let mut spliced = String::new();
    for line in v4.text.lines() {
        match v4
            .parts
            .iter()
            .find(|p| line.trim() == format!("include(\"{}\")", p.path))
        {
            Some(p) => spliced.push_str(&p.text),
            None => spliced.push_str(line),
        }
        spliced.push('\n');
    }
    let r = run(
        &spliced,
        &RunOptions {
            version: Version::V4,
            ..RunOptions::default()
        },
    );
    assert_eq!(r.result.as_deref(), Some("[15, 12, [6]]"), "{spliced}");
    // And the game's check of the main file, its includes resolved to the parts.
    let check = leekscript_vm::compile_with_includes(
        &v4.text,
        &leekscript_vm::CompileOptions {
            version: Version::V4,
            strict: false,
            manifest: None,
            name: "main.v4.leek",
        },
        &mut |_: &str, path: &str| {
            v4.parts
                .iter()
                .find(|p| p.path == path)
                .map(|p| (p.path.clone(), p.text.clone()))
        },
    );
    assert!(
        !check.diagnostics.iter().any(|d| d.is_error()),
        "{:?}",
        check.diagnostics
    );
}

#[test]
fn locals_named_like_block_functions() {
    // A local variable of the name of a block function (of another module, not imported) is
    // the variable: naming it is no call of the function.
    let lib = r#"
export @inline function walk(set) {
	set[0]++
}
export function run() {
	var s = [1]
	walk(s)
	return s[0]
}
"#;
    let main = r#"
import { run } from "lib.lsx"
function f() {
	var walk = [run(), 5]
	return count(walk) + walk[1]
}
return [f(), run()]
"#;
    runs_to(
        &[("main.lsx", main), ("lib.lsx", lib)],
        &CompileOptions::default(),
        "[7, 2]",
    );
}

#[test]
fn bare_members_are_not_captured_by_other_modules_names() {
    // Inside a class, a bare name of one of its members (own or inherited field, method of a
    // matching arity, static field) is the member, even when the bundle has a top-level name
    // of it from another module (LeekScript would read the top-level one). A local still wins.
    let grid = r#"
export function cells(i) { return [i * 100] }
export function size() { return -1 }
export function made() { return -2 }
export function total() { return -3 }
"#;
    let boxes = r#"
class Base {
	integer made
	constructor() { this.made = 3 }
}
export class Box extends Base {
	Array<integer> cells
	static integer total = 5
	constructor() {
		super()
		this.cells = [7, 8]
	}
	integer size() { return count(cells) }
	integer sum() { return cells[0] + cells[1] + size() + made }
	integer first(cells) { return cells[0] }
	static integer twice() { return total * 2 }
}
"#;
    let main = r#"
import { cells, size, made, total } from "grid.lsx"
import { Box } from "box.lsx"
var b = new Box()
return [b.sum(), cells(2)[0], size(), Box.twice(), b.first([9]), made() + total()]
"#;
    runs_to(
        &[("main.lsx", main), ("grid.lsx", grid), ("box.lsx", boxes)],
        &CompileOptions::default(),
        "[20, 200, -1, 10, 9, -5]",
    );
}

#[test]
fn value_classes_extend_value_classes() {
    // A @value subclass is its parent's field with the parent's methods it does not redefine;
    // it stands where the parent is expected. Calls resolve by static type: a redefinition
    // specialises the parent's method (same result on the subclass's values).
    let src = r#"
@value class Item {
	integer id
	get weapon() { return id < 100 }
	get cost() { return weapon ? id \ 10 : id % 10 }
	integer twice() { return 2 * cost }
}
@value class Weapon extends Item {
	get cost() { return id \ 10 }
	get hand() { return id + 1000 }
}
@value class Chip extends Item {
	get cost() { return id % 10 }
}
function total(Item i) { return i.twice() }
Weapon w = new Weapon(37)
Chip c = new Chip(123)
Array<Item> items = [w, c]
var s = 0
for (Item i in items) s += i.cost
return [w.cost, w.twice(), w.hand, c.cost, total(w), total(c), s, w.weapon]
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[3, 6, 1037, 3, 6, 6, 6, true]",
    );
    let t = &c.outputs[0].text;
    assert!(!t.contains("class "), "{t}");
    let errors = [
        (
            "@value class A { integer x }\n@value class B extends A { integer y }\nreturn 1",
            "no field of its own",
        ),
        (
            "@value class A { integer x }\nclass B extends A { }\nreturn 1",
            "cannot extend the @value class",
        ),
    ];
    for (src, want) in errors {
        let c = build(&[("main.lsx", src)], &CompileOptions::default());
        let msgs: Vec<String> = c.errors.iter().map(|e| c.render(e)).collect();
        assert!(msgs.iter().any(|m| m.contains(want)), "{src}: {msgs:?}");
    }
}

#[test]
fn host_constants_are_known_at_build_time() {
    // A global computed by functions reading host (game) constants is computed at build time
    // when the compile options give their values; the code keeps their names.
    let src = r#"
function shape(integer area) {
	var out = []
	for (var d = 0; d <= 2; d++) if (area == AREA_POINT ? d == 0 : d <= 1) push(out, d)
	return out
}
global T = [shape(a) for a in [1..2]]
return [T, rand() > 2 || AREA_POINT == 1]
"#;
    let mut options = CompileOptions {
        targets: vec![Version::V4],
        ..CompileOptions::default()
    };
    let c = build(&[("main.lsx", src)], &options);
    assert!(c.errors.is_empty());
    let t = &c.outputs[0].text;
    assert!(t.contains("global T"), "{t}");
    options
        .host_constants
        .insert("AREA_POINT".to_string(), "1".to_string());
    let c = build(&[("main.lsx", src)], &options);
    assert!(c.errors.is_empty());
    let t = &c.outputs[0].text;
    assert!(!t.contains("global T"), "{t}");
    assert!(t.contains("[[0], [0, 1]]"), "{t}");
    assert!(t.contains("AREA_POINT == 1"), "{t}");
}

#[test]
fn run_time_globals_stop_build_time_ones_only_when_they_can_read_them() {
    // A global computed at run time (it is written later) whose initialiser calls functions
    // reading no later global does not keep later globals from being computed at build time;
    // one whose call can read a later global does (that global is still null when it runs).
    let src = r#"
function blank(integer n) {
	var a = []
	fill(a, 0, n)
	return a
}
global A = blank(3)
function square(x) { return x * x }
global B = square(7)
function f() {
	A[0] = 1
	return B
}
return [f(), A]
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[49, [1, 0, 0]]",
    );
    let t = &c.outputs[0].text;
    assert!(!t.contains("square(7)"), "{t}");
    let src = r#"
function g() { return C }
global A = g()
function square(x) { return x * x }
global C = square(5)
return [A, C]
"#;
    let c = runs_to(
        &[("main.lsx", src)],
        &CompileOptions::default(),
        "[null, 25]",
    );
    let t = &c.outputs[0].text;
    // C stays a global assigned where it was (A reads it before).
    assert!(t.contains("global C"), "{t}");
}
