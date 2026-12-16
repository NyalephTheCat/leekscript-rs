//! Memory an AI allocated is released when the AI is dropped, reference cycles included
//! (NyalephTheCat/leekwars-generator#3): containers that hold each other, a closure that
//! captures itself, an instance a static field of its own class holds, an instance holding a
//! closure that captures `this` or one of its bound methods. What the host keeps stays intact.

use std::rc::{Rc, Weak};

use leekscript_runtime::{Ram, Value};
use leekscript_syntax::Version;
use leekscript_vm::{Ai, AiOptions, CompileOptions, NoHost, compile};

/// `add` and `put` of versions 4 and 5 (where `push` and `setPut` are methods).
const PRELUDE_V4: &str = "function add(c, x) { push(c, x) } function put(s, x) { setPut(s, x) }";
const PRELUDE_V5: &str = "function add(c, x) { c.push(x) } function put(s, x) { s.put(x) }";

/// Every kind of cycle a v4+ program can make, returned so the test can watch them.
const CYCLES: &str = r#"
class Node {
    next = null cb = null m = null
    constructor() { this.next = this this.cb = function() { return this } this.m = this.get }
    get() { return 1 }
}
class Holder { static Holder inst = new Holder() static items = [] }
function make() {
    var a = [] var b = [] add(a, b) add(b, a)
    var m = [:] var n = [:] m["x"] = n n["y"] = m
    var o = {} var p = {} o.p = p p.o = o
    var s = new Set() var t = [s] put(s, t)
    var me = [] add(me, me)
    var k = new Node()
    var f = function() { return f }
    var g = function() { return a }
    add(a, g)
    return [a, m, o, s, me, k, f, g]
}
var r
for (var i = 0; i < 1000; i++) { r = make() }
add(Holder.items, Holder.inst)
return r
"#;

/// Legacy arrays (versions 1 to 3) and closures.
const LEGACY_CYCLES: &str = r#"
var r = []
for (var i = 0; i < 1000; i++) {
    var a = [] var b = [] push(a, b) push(b, a)
    var f = function() { return f }
    var g = function() { return a }
    push(a, g)
    r = [a, f, g]
}
return r
"#;

/// A handle that tells whether a reference value is still alive.
type Probe = Box<dyn Fn() -> bool>;

fn probe<T: ?Sized + 'static>(rc: &Rc<T>) -> Probe {
    let w: Weak<T> = Rc::downgrade(rc);
    Box::new(move || w.strong_count() > 0)
}

/// Probes on a returned value and on what it holds (one level).
fn probes(v: &Value) -> Vec<Probe> {
    let mut out = Vec::new();
    let mut add = |v: &Value| match v {
        Value::Array(r) => out.push(probe(r)),
        Value::Map(r) => out.push(probe(r)),
        Value::Legacy(r) => out.push(probe(r)),
        Value::Set(r) => out.push(probe(r)),
        Value::Object(r) => out.push(probe(r)),
        Value::Instance(r) => out.push(probe(r)),
        Value::Function(r) => out.push(probe(r)),
        _ => {}
    };
    add(v);
    match v {
        Value::Array(a) => a.to_vec().iter().for_each(add),
        Value::Legacy(a) => a.values().iter().for_each(add),
        _ => {}
    }
    out
}

/// Runs `code` for `turns` turns on a fresh AI, drops the AI and returns the RAM units still
/// held and the number of watched values still alive.
fn leftover(code: &str, version: Version, turns: usize) -> (i64, usize) {
    let compiled = compile(code, &CompileOptions::new().version(version));
    assert!(compiled.is_ok(), "{:?}", compiled.diagnostics);
    let mut ai = Ai::new(&compiled, &AiOptions::default()).expect("ai");
    let ram: Ram = ai.ctx().ram.clone();
    let mut watched = Vec::new();
    for _ in 0..turns {
        let t = ai.run_turn(&mut NoHost, 20_000_000);
        assert!(t.error.is_none(), "{:?}", t.error);
        watched.extend(probes(&t.result));
    }
    assert!(ram.used() > 0);
    drop(ai);
    (ram.used(), watched.iter().filter(|alive| alive()).count())
}

#[test]
fn dropping_an_ai_releases_its_cycles() {
    for (version, prelude) in [(Version::V4, PRELUDE_V4), (Version::V5, PRELUDE_V5)] {
        let code = format!("{prelude}\n{CYCLES}");
        assert_eq!(leftover(&code, version, 3), (0, 0), "{version:?}");
    }
    for version in [Version::V1, Version::V2, Version::V3] {
        assert_eq!(leftover(LEGACY_CYCLES, version, 3), (0, 0), "{version:?}");
    }
}

/// Many AIs in one process (the generator plays many fights): nothing accumulates.
#[test]
fn many_runs_retain_nothing() {
    let code = "for (var i = 0; i < 2000; i++) { var a = [] var b = [] push(a, b) push(b, a) \
                var m = [:] var n = [:] m[1] = n n[2] = m }";
    let mut retained = 0;
    for _ in 0..20 {
        retained += leftover(&format!("{code} return [1]"), Version::V4, 3).0;
    }
    assert_eq!(retained, 0, "RAM units retained by dropped AIs");
}

/// Values the host keeps from a dropped AI keep their content (and what they reach, cycles
/// included) while the AI's garbage is freed; the host can free a kept cycle it dropped.
#[test]
fn kept_values_stay_intact() {
    let code = "var a = [] var b = [] push(a, b) push(b, a) \
                for (var i = 0; i < 100; i++) { var c = [] var d = [] push(c, d) push(d, c) } \
                return [a, [1, 2], {x: [3]}]";
    let compiled = compile(code, &CompileOptions::new());
    let mut ai = Ai::new(&compiled, &AiOptions::default()).expect("ai");
    let ram: Ram = ai.ctx().ram.clone();
    let kept = ai.run_turn(&mut NoHost, 1_000_000).result;
    assert_eq!(ram.live_containers(), 206);
    drop(ai);
    // The result, a and b, [1, 2], the object and [3].
    assert_eq!(ram.live_containers(), 6);
    let Value::Array(r) = &kept else {
        panic!("{kept:?}")
    };
    let items = r.to_vec();
    assert_eq!(items.len(), 3);
    let (Value::Array(a), Value::Array(pair), Value::Object(o)) = (&items[0], &items[1], &items[2])
    else {
        panic!("{items:?}")
    };
    let Some(Value::Array(b)) = a.get(0) else {
        panic!("a lost b")
    };
    assert!(matches!(b.get(0), Some(Value::Array(x)) if Rc::ptr_eq(&x, a)));
    drop(b);
    assert_eq!(format!("{:?}", pair.to_vec()), "[1, 2]");
    assert!(matches!(o.get(&"x".into()), Some(Value::Array(x)) if x.len() == 1));
    drop((items, kept));
    // a and b only hold each other now.
    assert_eq!(ram.live_containers(), 2);
    assert_eq!(ram.collect_cycles(), 2);
    assert_eq!((ram.used(), ram.live_containers()), (0, 0));
}
