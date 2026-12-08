//! Tests of the public API: host functions, budgets, logs.

use leekscript_host::{FnId, HostFunction, HostManifest, HostType};
use leekscript_runtime::{ErrorCode, LogEntry, RuntimeError, Value};
use leekscript_syntax::Version;
use leekscript_vm::{HostFunctions, HostVm, RunOptions, run, run_hosted};

fn options() -> RunOptions {
    RunOptions::default()
}

#[test]
fn result_and_ops() {
    let out = run("var a = 3 while (a != 0) { a-- } return 1", &options());
    assert_eq!(out.result.as_deref(), Some("1"));
    // Operations §2.3 worked example.
    assert_eq!(out.ops, 11);
}

#[test]
fn host_function() {
    struct Life(usize);
    impl HostFunctions for Life {
        fn call(
            &mut self,
            _: FnId,
            args: &[Value],
            vm: &mut dyn HostVm,
        ) -> Result<Value, RuntimeError> {
            self.0 += 1;
            vm.ctx().charge(2)?;
            Ok(Value::Int(100 + args.len() as i64))
        }
    }
    let mut manifest = HostManifest::new("api", "1");
    manifest.functions.push(
        HostFunction::new(FnId(1), "getLife", HostType::Int)
            .param("entity", HostType::Any)
            .optional_from(0)
            .cost(15),
    );
    let mut host = Life(0);
    let out = run_hosted(
        "return getLife() + getLife(1)",
        &options(),
        Some(&manifest),
        &mut host,
    );
    assert_eq!(out.result.as_deref(), Some("201"));
    assert_eq!(host.0, 2);
    // `+` 1, two fixed costs 15, two dynamic charges 2.
    assert_eq!(out.ops, 1 + 15 * 2 + 2 * 2);
    // Arity is checked by the analysis.
    let out = run_hosted(
        "return getLife(1, 2)",
        &options(),
        Some(&manifest),
        &mut host,
    );
    assert_eq!(
        out.compile_error().map(|d| d.code.name()),
        Some("INVALID_PARAMETER_COUNT")
    );
}

#[test]
fn operation_budget() {
    let mut opts = options();
    opts.max_ops = 1_000;
    let out = run("var i = 0 while (true) { i++ }", &opts);
    let e = out.error.expect("budget exceeded");
    assert_eq!(e.code, ErrorCode::TooMuchOperations);
    assert!(out.ops >= 1_000);
}

#[test]
fn stack_overflow() {
    let mut opts = options();
    opts.max_depth = 200;
    let out = run("function f(n) { return f(n + 1) } return f(0)", &opts);
    assert_eq!(out.error.map(|e| e.code), Some(ErrorCode::Stackoverflow));
}

#[test]
fn logs_and_v5() {
    let mut opts = options();
    opts.version = Version::V5;
    let out = run("debug('hi') var a = [1, 2] return a.map(x -> x * 2)", &opts);
    assert_eq!(out.result.as_deref(), Some("[2, 4]"));
    assert!(matches!(&out.logs[0], LogEntry::Console { text, .. } if text == "hi"));
    let out = run("var a = [] return a[3]", &options());
    assert_eq!(out.result.as_deref(), Some("null"));
    assert!(matches!(
        &out.logs[0],
        LogEntry::System {
            code: ErrorCode::ArrayOutOfBound,
            ..
        }
    ));
}
