//! Compiled code releases what an AI allocated when the AI is dropped, reference cycles
//! included (NyalephTheCat/leekwars-generator#3; the interpreter's checks are in
//! `leekscript-vm/tests/release.rs`).

use leekscript_jit::ExecMode;
use leekscript_runtime::Ram;
use leekscript_syntax::Version;
use leekscript_vm::{AiOptions, CompileOptions, NoHost, compile};

/// Containers that hold each other, built in compiled bodies (typed locals, loops).
const V4: &str = r#"
class Node { next = null constructor() { this.next = this } }
class Holder { static Holder inst = new Holder() static items = [] }
function pairs(integer n) {
    var keep = []
    for (var i = 0; i < n; i++) {
        var a = [i] var b = [i] push(a, b) push(b, a)
        var m = [:] var o = {} m[i] = o o.m = m
        var k = new Node()
        var f = function() { return f }
        push(a, f)
        keep = [a, m, k]
    }
    return keep
}
push(Holder.items, Holder.inst)
return pairs(2000)
"#;

/// Version 5: the same with methods.
const V5: &str = r#"
class Node { next = null constructor() { this.next = this } }
function pairs(integer n) {
    var keep = []
    for (var i = 0; i < n; i++) {
        var a = [i] var b = [i] a.push(b) b.push(a)
        var m = [:] var o = {} m[i] = o o.m = m
        var k = new Node()
        keep = [a, m, k]
    }
    return keep
}
return pairs(2000)
"#;

/// Versions 2 and 3: legacy arrays.
const LEGACY: &str = r#"
function pairs(n) {
    var keep = []
    for (var i = 0; i < n; i++) {
        var a = [i] var b = [i] push(a, b) push(b, a)
        keep = a
    }
    return keep
}
return pairs(2000)
"#;

#[test]
fn jit_ai_releases_its_cycles() {
    for (version, code) in [
        (Version::V2, LEGACY),
        (Version::V3, LEGACY),
        (Version::V4, V4),
        (Version::V5, V5),
    ] {
        let compiled = compile(code, &CompileOptions::new().version(version));
        assert!(compiled.is_ok(), "{:?}", compiled.diagnostics);
        assert!(leekscript_jit::backend(&compiled).is_some(), "{version:?}");
        let mut ai = ExecMode::Jit
            .ai(&compiled, &AiOptions::default())
            .expect("ai");
        let ram: Ram = ai.ctx().ram.clone();
        for _ in 0..3 {
            let t = ai.run_turn(&mut NoHost, 20_000_000);
            assert!(t.error.is_none(), "{version:?}: {:?}", t.error);
        }
        assert!(ram.live_containers() > 6000, "{version:?}");
        drop(ai);
        assert_eq!(
            (ram.used(), ram.live_containers()),
            (0, 0),
            "{version:?}: RAM units and containers left"
        );
    }
}
