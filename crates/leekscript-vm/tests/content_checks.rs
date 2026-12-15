//! v5 typed content checks apply to values whose static type is exactly `any`: a ternary or
//! `??` mixing `any` with another type is a compound type in the reference (`any |
//! Array<integer>`, `any | null`) and is not checked. Operation counts measured in a fight
//! on the Java generator (2026-12-15, leekwars-tmp/lsx-oracle/ck2.leek).

use leekscript_syntax::Version;
use leekscript_vm::{RunOptions, run};

#[test]
fn field_initialisers_check_exactly_any() {
    let code = r#"
class A { static S = null
 Array<integer> arr = A.S }
class B { static S = null static F = true
 Array<integer> arr = B.F ? B.S : [1, 2] }
class C { static S = null
 Array<integer> arr = C.S ?? null }
class D { static S = null static F = true
 Array<integer> arr = D.F ? (D.S ?? null) ?? null : [1, 2] }
A.S = [1, 2, 3] B.S = [1, 2, 3] C.S = [1, 2, 3] D.S = [1, 2, 3]
var r = []
var t = getOperations(); var a = new A(); t = getOperations() - t; Array.push(r, t)
t = getOperations(); var b = new B(); t = getOperations() - t; Array.push(r, t)
t = getOperations(); var c = new C(); t = getOperations() - t; Array.push(r, t)
t = getOperations(); var d = new D(); t = getOperations() - t; Array.push(r, t)
B.F = false
t = getOperations(); b = new B(); t = getOperations() - t; Array.push(r, t)
return r
"#;
    let out = run(
        code,
        &RunOptions {
            version: Version::V5,
            ..RunOptions::default()
        },
    );
    // Java: A 7, B 4, C 4, D 6, B normal 8.
    assert_eq!(out.result.as_deref(), Some("[7, 4, 4, 6, 8]"));
}

/// Field assignments: the content is checked where the store is compiled with the value's
/// static type (receiver `this`, implicit, or statically of the class; static fields), only for
/// a value exactly `any`; a value already of the field's type is stored as it is; a receiver
/// of unknown type stores without any check. Java (2026-12-15, leekwars-tmp/lsx-ctor/p2.leek,
/// p5.leek): 5 5 6 6 4 4, 4 23, `[1, "b"]` accepted.
#[test]
fn field_assignments_follow_static_types() {
    let code = r#"
function pass(x) { return x }
class Q { Array<integer> arr = []
  static Array<integer> S
  constructor() {}
  set(Array<integer> xs) { arr = xs }
  setThis(Array<integer> xs) { this.arr = xs }
  static st(Array<integer> xs) { Q.S = xs }
}
function g(Array<integer> xs) { Array<integer> l = xs return l }
var q = new Q()
var a = [1, 2]
var r = []
var t = getOperations(); q.set(a); t = getOperations() - t; Array.push(r, t)
t = getOperations(); q.setThis(a); t = getOperations() - t; Array.push(r, t)
t = getOperations(); Q.st(a); t = getOperations() - t; Array.push(r, t)
t = getOperations(); g(a); t = getOperations() - t; Array.push(r, t)
Array<integer> b = [1, 2]
t = getOperations(); q.arr = b; t = getOperations() - t; Array.push(r, t)
t = getOperations(); q.arr = a; t = getOperations() - t; Array.push(r, t)
var big = pass([1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20])
t = getOperations(); q.arr = big; t = getOperations() - t; Array.push(r, t)
t = getOperations(); Q.S = big; t = getOperations() - t; Array.push(r, t)
q.arr = pass([1, "b"])
Array.push(r, q.arr)
return r
"#;
    let out = run(
        code,
        &RunOptions {
            version: Version::V5,
            ..RunOptions::default()
        },
    );
    assert_eq!(
        out.result.as_deref(),
        Some(r#"[5, 5, 6, 6, 4, 4, 4, 23, [1, "b"]]"#)
    );
}
