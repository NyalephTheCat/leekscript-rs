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
