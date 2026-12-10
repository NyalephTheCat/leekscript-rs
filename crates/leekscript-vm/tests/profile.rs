//! Operation profiles: attribution to functions and lines, totals exact, nothing observable
//! changed.

use leekscript_syntax::Version;
use leekscript_vm::profile::{FunctionKind, Profile};
use leekscript_vm::{Ai, AiOptions, CompileOptions, NoHost, TurnOutcome, compile};

const PROGRAM: &str = "\
function leaf(x) {
\treturn x + 1
}
function mid(n) {
\tvar s = 0
\tfor (var i = 0; i < n; i++) {
\t\ts += leaf(i)
\t}
\treturn s
}
class A {
\tm() { return mid(3) }
}
function rec(n) { return n <= 0 ? 0 : 1 + rec(n - 1) }
var a = new A()
var r = a.m() + a.m()
var f = function(x) { return leaf(x) * 2 }
r += f(1)
r += rec(5)
var g = arrayMap([1, 2, 3], x -> x * x)
return r
";

/// Runs `source` once (profiled or not) with `budget`.
fn turn(source: &str, profiled: bool, budget: i64) -> (TurnOutcome, Option<Profile>) {
    let compiled = compile(
        source,
        &CompileOptions::new().version(Version::V4).name("p.leek"),
    );
    assert!(compiled.is_ok(), "{:?}", compiled.diagnostics);
    let mut ai = Ai::new(&compiled, &AiOptions::default()).expect("compiled");
    ai.set_profiling(profiled);
    let out = ai.run_turn(&mut NoHost, budget);
    (out, ai.take_profile())
}

fn f<'a>(p: &'a Profile, name: &str) -> &'a leekscript_vm::profile::FunctionStat {
    p.function(name)
        .unwrap_or_else(|| panic!("{name} not in {:#?}", p.functions))
}

/// The totals of a profile are consistent with each other and with the run's operations.
fn check_totals(p: &Profile, ops: i64) {
    assert_eq!(p.total, ops);
    assert_eq!(p.functions.iter().map(|f| f.self_ops).sum::<i64>(), ops);
    assert_eq!(p.lines.iter().map(|l| l.self_ops).sum::<i64>(), ops);
    let run = f(p, "<run>");
    assert_eq!(run.kind, FunctionKind::Run);
    assert_eq!(run.calls, p.runs);
    assert_eq!(run.inclusive_ops, ops);
    for x in &p.functions {
        assert!(x.inclusive_ops >= x.self_ops, "{x:?}");
    }
}

#[test]
fn functions_and_lines() {
    let (out, p) = turn(PROGRAM, true, 1_000_000);
    assert!(out.error.is_none(), "{:?}", out.error);
    let p = p.expect("profiling");
    check_totals(&p, out.ops);
    assert_eq!(p.runs, 1);
    // `x + 1`: one operation per call (the entry charge is the caller's).
    let leaf = f(&p, "leaf");
    assert_eq!(
        (leaf.kind, leaf.calls, leaf.self_ops, leaf.inclusive_ops),
        (FunctionKind::Function, 7, 7, 7)
    );
    assert_eq!((leaf.file.as_str(), leaf.line), ("p.leek", 2));
    // Its own loop, plus the six calls of `leaf` (1 each) for the inclusive total.
    let mid = f(&p, "mid");
    assert_eq!(
        (mid.calls, mid.self_ops, mid.inclusive_ops),
        (2, 36, 36 + 6)
    );
    // The two entry charges of `mid`, then `mid` inclusive.
    let m = f(&p, "A.m");
    assert_eq!(
        (m.kind, m.calls, m.self_ops, m.inclusive_ops),
        (FunctionKind::Method, 2, 2, 2 + 42)
    );
    // Recursion: the inclusive total counts the outermost call only.
    let rec = f(&p, "rec");
    assert_eq!((rec.calls, rec.self_ops, rec.inclusive_ops), (6, 27, 27));
    // Lambdas are named after where they are created; called by the library too.
    let lambda = f(&p, "lambda@p.leek:17");
    assert_eq!(
        (
            lambda.kind,
            lambda.calls,
            lambda.self_ops,
            lambda.inclusive_ops
        ),
        (FunctionKind::Lambda, 1, 3, 4)
    );
    let square = f(&p, "lambda@p.leek:20");
    assert_eq!((square.calls, square.self_ops), (3, 6));
    let main = f(&p, "<main>");
    assert_eq!(
        (main.kind, main.calls, main.line),
        (FunctionKind::Main, 1, 15)
    );
    assert_eq!(main.inclusive_ops, out.ops);
    assert_eq!(
        main.self_ops,
        out.ops
            - [leaf, mid, m, rec, lambda, square]
                .iter()
                .map(|x| x.self_ops)
                .sum::<i64>()
    );
    // Lines: the loop body ran six times; with its calls of `leaf` inclusive.
    let body: Vec<_> = p.line("p.leek", 7).collect();
    assert_eq!(body.len(), 1);
    assert_eq!(p.functions[body[0].function].name, "mid");
    assert_eq!(
        (body[0].hits, body[0].self_ops, body[0].inclusive_ops),
        (6, 28, 34)
    );
    // `var r = a.m() + a.m()`: 4 of its own, both calls inclusive.
    let both: Vec<_> = p.line("p.leek", 16).collect();
    assert_eq!(
        (both[0].hits, both[0].self_ops, both[0].inclusive_ops),
        (1, 4, 48)
    );
}

#[test]
fn nothing_observable_changes() {
    for budget in [1_000_000, 60, 25] {
        let (plain, none) = turn(PROGRAM, false, budget);
        let (profiled, p) = turn(PROGRAM, true, budget);
        assert!(none.is_none());
        assert_eq!(plain.ops, profiled.ops);
        assert_eq!(
            format!("{:?}", plain.result),
            format!("{:?}", profiled.result)
        );
        assert_eq!(plain.error.is_some(), profiled.error.is_some());
        assert_eq!(profiled.error.is_some(), budget < 1_000_000);
        assert_eq!(plain.trace, profiled.trace);
        assert_eq!(format!("{:?}", plain.logs), format!("{:?}", profiled.logs));
        // Out of operations in the middle of calls: everything still adds up.
        check_totals(&p.expect("profiling"), profiled.ops);
    }
}

#[test]
fn turns_and_merge() {
    let source = "\
global calls = 0
function work(n) { var s = 0 for (var i = 0; i < n; i++) { s += i } return s }
calls++
return work(calls * 10)
";
    let compiled = compile(source, &CompileOptions::new().name("t.leek"));
    let mut ai = Ai::new(&compiled, &AiOptions::default()).expect("compiled");
    ai.set_profiling(true);
    assert!(ai.is_profiling());
    let mut sum = Profile::default();
    let mut ops = 0;
    for turn in 1..=3 {
        let out = ai.run_turn(&mut NoHost, 1_000_000);
        let p = ai.take_profile().expect("profiling");
        check_totals(&p, out.ops);
        // The global initialisation runs at the first turn only.
        assert_eq!(f(&p, "work").calls, 1, "turn {turn}");
        let map = sum.merge(&p);
        assert_eq!(map.len(), p.functions.len());
        ops += out.ops;
    }
    check_totals(&sum, ops);
    assert_eq!(sum.runs, 3);
    assert_eq!(f(&sum, "work").calls, 3);
    // A run of the static initialisation alone, then a turn: two runs.
    let mut ai = Ai::new(&compiled, &AiOptions::default()).expect("compiled");
    ai.set_profiling(true);
    ai.init(&mut NoHost).expect("init");
    let init = ai.ctx().ops.operations();
    let out = ai.run_turn(&mut NoHost, 1_000_000);
    let p = ai.take_profile().expect("profiling");
    assert_eq!(p.runs, 2);
    assert_eq!(p.total, init + out.ops);
    ai.set_profiling(false);
    assert!(ai.take_profile().is_none());
}
