//! The host boundary: a tiny test host (fixed and dynamic costs, callbacks, constants) and
//! persistent AIs run turn after turn.

use std::collections::HashMap;

use leekscript_host::{ConstValue, FnId, HostConstant, HostFunction, HostManifest, HostType};
use leekscript_runtime::{ErrorCode, FileSource, Files, LogEntry, RuntimeError, Value};
use leekscript_syntax::{Version, resolve_relative};
use leekscript_vm::{
    Ai, AiOptions, CompileOptions, Compiled, HostFunctions, HostVm, RunOptions, array, compile,
    compile_with_includes, int_arg, map, run, run_hosted,
};

const GET_LIFE: FnId = FnId(1);
const BURN: FnId = FnId(2);
const APPLY: FnId = FnId(3);
const STORE: FnId = FnId(4);
const CELLS: FnId = FnId(5);
const BOOM: FnId = FnId(6);
const OLD: FnId = FnId(7);
const NEW: FnId = FnId(8);
const INFO: FnId = FnId(9);
const AWAKEN: FnId = FnId(10);
const ECHO_FILE: FnId = FnId(11);

fn manifest() -> HostManifest {
    let mut m = HostManifest::new("test-host", "1");
    let f = &mut m.functions;
    f.push(
        HostFunction::new(GET_LIFE, "getLife", HostType::Int)
            .param("entity", HostType::Int.nullable())
            .optional_from(0)
            .cost(15),
    );
    // Fixed cost 1, then charges its argument.
    f.push(
        HostFunction::new(BURN, "burn", HostType::Void)
            .param("n", HostType::Int)
            .cost(1),
    );
    // Calls `f(x)` back and returns its result.
    f.push(
        HostFunction::new(APPLY, "apply", HostType::Any)
            .param("f", HostType::Function)
            .param("x", HostType::Any)
            .cost(2),
    );
    f.push(HostFunction::new(STORE, "store", HostType::Void).param("f", HostType::Function));
    f.push(HostFunction::new(
        CELLS,
        "cells",
        HostType::array(HostType::Int),
    ));
    f.push(HostFunction::new(BOOM, "boom", HostType::Void));
    f.push(
        HostFunction::new(OLD, "oldLife", HostType::Int)
            .versions(1, Some(3))
            .replaced_by("getLife"),
    );
    f.push(HostFunction::new(NEW, "newThing", HostType::Int).versions(5, None));
    f.push(HostFunction::new(
        INFO,
        "info",
        HostType::map(HostType::String, HostType::Any),
    ));
    // Runs the stored callback with a fresh counter, billed afterwards (plant awakening).
    f.push(HostFunction::new(AWAKEN, "awaken", HostType::Any).cost(3));
    // A file argument: returns what it receives (the file's text, or null).
    f.push(
        HostFunction::new(ECHO_FILE, "echoFile", HostType::Any)
            .param("path", HostType::String)
            .file_argument(),
    );
    m.constants
        .push(HostConstant::new("CELL_COUNT", ConstValue::Int(613)));
    m.constants
        .push(HostConstant::new("RATIO", ConstValue::Real(0.5)));
    m.constants.push(HostConstant::new(
        "HOST_NAME",
        ConstValue::String("leek".into()),
    ));
    m.constants.push(HostConstant {
        name: "OLD_CONST".into(),
        value: ConstValue::Int(1),
        since: 1,
        until: Some(3),
    });
    assert_eq!(m.validate(), Ok(()));
    m
}

#[derive(Default)]
struct TestHost {
    life: i64,
    calls: HashMap<FnId, usize>,
    stored: Option<Value>,
    awaken_ops: i64,
    skip_awaken: bool,
}

impl HostFunctions for TestHost {
    fn call(
        &mut self,
        id: FnId,
        args: &[Value],
        vm: &mut dyn HostVm,
    ) -> Result<Value, RuntimeError> {
        *self.calls.entry(id).or_default() += 1;
        match id {
            GET_LIFE => {
                let entity = int_arg(vm.ctx(), args, 0)?;
                Ok(Value::Int(self.life + entity))
            }
            BURN => {
                let n = int_arg(vm.ctx(), args, 0)?;
                vm.ctx().charge(n)?;
                Ok(Value::Null)
            }
            APPLY => {
                let f = args[0].clone();
                // The callback may call host functions again: the host lends itself back.
                vm.call(self, &f, &args[1..])
            }
            STORE => {
                self.stored = Some(args[0].clone());
                Ok(Value::Null)
            }
            CELLS => {
                let ctx = vm.ctx();
                array(ctx, vec![Value::Int(1), Value::Int(2), Value::Int(3)])
            }
            BOOM => Err(RuntimeError::interrupted("boom")),
            ECHO_FILE => Ok(args[0].clone()),
            OLD => Ok(Value::Int(-1)),
            NEW => Ok(Value::Int(5)),
            INFO => map(
                vm.ctx(),
                vec![
                    (Value::from("name"), Value::from("leek")),
                    (Value::from("level"), Value::Int(301)),
                ],
            ),
            AWAKEN if self.skip_awaken => Ok(Value::Int(8)),
            AWAKEN => {
                let f = self.stored.clone().unwrap_or_default();
                let saved = vm.ctx().ops.operations();
                vm.ctx().ops.reset();
                let r = vm.call(self, &f, &[Value::Int(7)]);
                let spent = vm.ctx().ops.operations();
                self.awaken_ops = spent;
                vm.ctx().ops.set_operations(saved);
                vm.ctx().charge_unchecked(spent);
                r
            }
            _ => Ok(Value::Null),
        }
    }
}

fn compile_v(source: &str, version: Version, m: &HostManifest) -> Compiled {
    compile(source, &CompileOptions::new().version(version).manifest(m))
}

fn new_ai(source: &str, m: &HostManifest) -> Ai {
    let c = compile_v(source, Version::V4, m);
    assert!(c.is_ok(), "{:?}", c.diagnostics);
    Ai::new(&c, &AiOptions::default()).unwrap()
}

/// Operations of a one-shot run.
fn ops(source: &str, m: &HostManifest) -> i64 {
    let out = run_hosted(
        source,
        &RunOptions::default(),
        Some(m),
        &mut TestHost::default(),
    );
    assert!(
        out.error.is_none() && out.compile_error().is_none(),
        "{out:?}"
    );
    out.ops
}

#[test]
fn fixed_cost_is_charged_like_a_library_function() {
    let m = manifest();
    // `burn` costs 1 + its argument; `abs` (cost 1) is the reference charge site.
    assert_eq!(
        ops("var a = burn(0)", &m),
        run("var a = abs(0)", &RunOptions::default()).ops
    );
    assert_eq!(ops("var a = burn(10)", &m), ops("var a = burn(0)", &m) + 10);
    // getLife: cost 15 in a return pre-charge, inside an expression, as an argument.
    assert_eq!(ops("return getLife()", &m), 15);
    assert_eq!(
        ops("var x = 1 + getLife(2)", &m),
        run("var x = 1 + abs(2)", &RunOptions::default()).ops + 14
    );
    // Through a value: fixed cost at the call, plus the value call itself.
    assert_eq!(
        ops("var f = getLife var x = f()", &m),
        run("var f = abs var x = f(1)", &RunOptions::default()).ops + 14
    );
}

#[test]
fn constants() {
    let m = manifest();
    let out = run_hosted(
        "return [CELL_COUNT, RATIO, HOST_NAME, CELL_COUNT + 1]",
        &RunOptions::default(),
        Some(&m),
        &mut TestHost::default(),
    );
    assert_eq!(out.result.as_deref(), Some("[613, 0.5, \"leek\", 614]"));
    // Statically typed: a string constant is not an integer.
    let c = compile("integer x = HOST_NAME", &CompileOptions::new().manifest(&m));
    assert!(
        c.diagnostics.iter().any(|d| d.is_error()),
        "{:?}",
        c.diagnostics
    );
    // Version range: unknown outside it.
    let c = compile_v("return OLD_CONST", Version::V4, &m);
    assert_eq!(
        c.diagnostics.first().map(|d| d.code.name()),
        Some("UNKNOWN_VARIABLE_OR_FUNCTION")
    );
    assert!(compile_v("return OLD_CONST", Version::V3, &m).is_ok());
    // Without the manifest, the names are unknown.
    let out = run("return CELL_COUNT", &RunOptions::default());
    assert_eq!(
        out.compile_error().map(|d| d.code.name()),
        Some("UNKNOWN_VARIABLE_OR_FUNCTION")
    );
}

#[test]
fn version_gating_and_arity() {
    let m = manifest();
    let code = |src: &str, v| {
        compile_v(src, v, &m)
            .diagnostics
            .iter()
            .find(|d| d.is_error())
            .map(|d| (d.code.name(), d.params.clone()))
    };
    assert_eq!(code("return oldLife()", Version::V3), None);
    assert_eq!(
        code("return oldLife()", Version::V4),
        Some((
            "REMOVED_FUNCTION_REPLACEMENT",
            vec!["3".into(), "4".into(), "getLife".into()]
        ))
    );
    assert_eq!(
        code("return newThing()", Version::V4),
        Some(("FUNCTION_NOT_AVAILABLE", vec!["5".into(), "4".into()]))
    );
    assert_eq!(code("return newThing()", Version::V5), None);
    assert_eq!(
        code("return getLife(1, 2)", Version::V4).map(|c| c.0),
        Some("INVALID_PARAMETER_COUNT")
    );
    // v1–2: a wrong count only warns, extra arguments are dropped.
    let c = compile_v("return getLife(1, 2)", Version::V2, &m);
    assert!(c.is_ok());
    assert_eq!(
        c.diagnostics.first().map(|d| d.code.name()),
        Some("INVALID_PARAMETER_COUNT")
    );
    // Argument types are checked like the library's.
    let c = compile(
        "return burn('x')",
        &CompileOptions::new().manifest(&m).strict(true),
    );
    assert_eq!(
        c.diagnostics.first().map(|d| d.code.name()),
        Some("WRONG_ARGUMENT_TYPE")
    );
    // Unknown names keep the usual diagnostic.
    assert_eq!(
        code("return nope()", Version::V4).map(|c| c.0),
        Some("UNKNOWN_VARIABLE_OR_FUNCTION")
    );
}

#[test]
fn globals_persist_locals_reset() {
    let m = manifest();
    let mut ai = new_ai(
        "global turns = 0 var local = 0 turns++ local++ return [turns, local, getLife()]",
        &m,
    );
    let mut host = TestHost {
        life: 100,
        ..TestHost::default()
    };
    for t in 1..=3 {
        host.life = 100 - t;
        let out = ai.run_turn(&mut host, 1_000_000);
        assert!(out.error.is_none(), "{out:?}");
        let s = ai.with_runtime(&mut host, |h| {
            leekscript_runtime::render::export(h, &out.result)
        });
        assert_eq!(
            s.unwrap().to_string_lossy(),
            format!("[{t}, 1, {}]", 100 - t)
        );
    }
    assert_eq!(host.calls[&GET_LIFE], 3);
}

#[test]
fn static_initialisation_runs_once_in_the_first_turn() {
    let m = manifest();
    let mut ai = new_ai(
        "class A { static x = burn(100) static n = 0 } A.n++ return A.n",
        &m,
    );
    let mut host = TestHost::default();
    let first = ai.run_turn(&mut host, 1_000_000);
    let second = ai.run_turn(&mut host, 1_000_000);
    assert!(matches!(first.result, Value::Int(1)));
    assert!(matches!(second.result, Value::Int(2)));
    assert_eq!(host.calls[&BURN], 1);
    // The initialisation is charged to the first turn (after its reset).
    assert!(first.ops >= second.ops + 100);
}

#[test]
fn budget_is_per_turn() {
    let m = manifest();
    let mut ai = new_ai("global n = 0 n++ burn(n * 400) return n", &m);
    let mut host = TestHost::default();
    let first = ai.run_turn(&mut host, 1_000);
    assert!(first.error.is_none());
    let second = ai.run_turn(&mut host, 1_000);
    assert!(second.error.is_none());
    // Turn 3 charges 1200 + statements: over the budget; the counter keeps the overflow.
    let third = ai.run_turn(&mut host, 1_000);
    let e = third.error.expect("budget exceeded");
    assert_eq!(e.code, ErrorCode::TooMuchOperations);
    assert!(third.ops >= 1_000);
    // The next turn starts afresh with the global state kept (n = 4 now).
    let fourth = ai.run_turn(&mut host, 10_000);
    assert!(fourth.error.is_none());
    assert!(matches!(fourth.result, Value::Int(4)));
    // Same exact charge every turn when nothing else changes.
    let mut a = ai_fixed(&m);
    let o1 = a.run_turn(&mut host, 1_000_000).ops;
    let o2 = a.run_turn(&mut host, 1_000_000).ops;
    assert_eq!(o1, o2);
    assert_eq!(o1, ops("burn(5) return getLife()", &m));
}

fn ai_fixed(m: &HostManifest) -> Ai {
    new_ai("burn(5) return getLife()", m)
}

#[test]
fn errors_end_the_turn_only() {
    let m = manifest();
    let mut ai = new_ai(
        "global n = 0 n++ debug('turn ' + n) if (n == 2) { boom() } if (n == 3) { var a = [] var b = a[5] } return n",
        &m,
    );
    let mut host = TestHost::default();
    let t1 = ai.run_turn(&mut host, 1_000_000);
    assert!(t1.error.is_none());
    assert!(matches!(&t1.logs[..], [LogEntry::Console { text, .. }] if text == "turn 1"));
    let t2 = ai.run_turn(&mut host, 1_000_000);
    assert_eq!(t2.error.map(|e| e.code), Some(ErrorCode::AiInterrupted));
    assert!(matches!(&t2.logs[..], [LogEntry::Console { text, .. }] if text == "turn 2"));
    // A logged (non-fatal) error stays in the turn's log.
    let t3 = ai.run_turn(&mut host, 1_000_000);
    assert!(t3.error.is_none());
    assert_eq!(t3.logs.len(), 2);
    let t4 = ai.run_turn(&mut host, 1_000_000);
    assert!(matches!(t4.result, Value::Int(4)));
    // Deep recursion ends the turn, the next one runs normally.
    let mut ai2 = {
        let c = compile_v(
            "global k = 0 k++ function f(n) { return f(n + 1) } if (k == 1) f(0) return k",
            Version::V4,
            &m,
        );
        Ai::new(
            &c,
            &AiOptions {
                max_depth: 100,
                ..AiOptions::default()
            },
        )
        .unwrap()
    };
    let r = ai2.run_turn(&mut host, 10_000_000);
    assert_eq!(r.error.map(|e| e.code), Some(ErrorCode::Stackoverflow));
    let r = ai2.run_turn(&mut host, 10_000_000);
    assert!(matches!(r.result, Value::Int(2)), "{r:?}");
}

#[test]
fn callbacks_reenter_the_vm_and_the_host() {
    let m = manifest();
    // The callback calls a host function (getLife) while `apply` is running.
    let mut ai = new_ai(
        "global total = 0 total += apply(function(x) { return x + getLife(1) }, 10) return total",
        &m,
    );
    let mut host = TestHost {
        life: 5,
        ..TestHost::default()
    };
    let out = ai.run_turn(&mut host, 1_000_000);
    assert!(matches!(out.result, Value::Int(16)), "{out:?}");
    let out = ai.run_turn(&mut host, 1_000_000);
    assert!(matches!(out.result, Value::Int(32)));
    // Host function values as callbacks of library functions.
    let out = run_hosted(
        "return arrayMap([1, 2], getLife)",
        &RunOptions::default(),
        Some(&m),
        &mut TestHost {
            life: 10,
            ..TestHost::default()
        },
    );
    assert_eq!(out.result.as_deref(), Some("[11, 12]"));
    let out = run_hosted(
        "return [getLife, getLife == getLife]",
        &RunOptions::default(),
        Some(&m),
        &mut TestHost::default(),
    );
    assert_eq!(out.result.as_deref(), Some("[#Function getLife, true]"));
}

#[test]
fn stored_closures_run_on_the_owner_instance() {
    let m = manifest();
    // A summon's AI: a closure stored by the host, later run on the summoner's instance with
    // its counter (no reset), sharing its globals.
    let mut ai = new_ai(
        "global seen = [] global bulbRuns = 0 \
         if (count(seen) == 0) store(function(trigger) { bulbRuns++ push(seen, trigger) return bulbRuns }) \
         push(seen, 'main') return count(seen)",
        &m,
    );
    let mut host = TestHost::default();
    let turn = ai.run_turn(&mut host, 1_000_000);
    assert!(turn.error.is_none(), "{turn:?}");
    let f = host.stored.clone().expect("stored callback");
    assert_eq!(ai.param_count(&f), Some(1));
    let before = ai.ctx().ops.operations();
    let bulb = ai.call(&mut host, &f, &[Value::Null]);
    assert!(matches!(bulb.result, Value::Int(1)), "{bulb:?}");
    assert!(bulb.ops > before, "the summoner's counter continues");
    let turn = ai.run_turn(&mut host, 1_000_000);
    assert!(matches!(turn.result, Value::Int(3)));
    // Plant awakening from inside a host call: fresh counter, billed afterwards.
    let mut ai = ai_awaken(&m);
    let out = ai.run_turn(&mut host, 1_000_000);
    assert!(matches!(out.result, Value::Int(8)), "{out:?}");
    assert!(host.awaken_ops > 0);
    let mut skipped = ai_awaken(&m);
    let mut skip_host = TestHost {
        skip_awaken: true,
        ..TestHost::default()
    };
    let plain = skipped.run_turn(&mut skip_host, 1_000_000);
    assert!(matches!(plain.result, Value::Int(8)));
    assert_eq!(out.ops - plain.ops, host.awaken_ops);
    // Hooks are user functions looked up by name.
    let mut ai = new_ai(
        "global g = 1 function beforeFight() { return g + 40 } g++ return g",
        &m,
    );
    let hook = ai.function("beforeFight").expect("hook");
    assert!(ai.function("missing").is_none());
    let r = ai.call(&mut host, &hook, &[]);
    assert!(matches!(r.result, Value::Int(40)), "{r:?}");
    assert!(matches!(
        ai.run_turn(&mut host, 1_000_000).result,
        Value::Int(2)
    ));
    let r = ai.call(&mut host, &hook, &[]);
    assert!(matches!(r.result, Value::Int(42)), "{r:?}");
}

fn ai_awaken(m: &HostManifest) -> Ai {
    new_ai(
        "global first = true if (first) { first = false store(function(t) { return t + 1 }) return awaken() } return 0",
        m,
    )
}

#[test]
fn values_follow_the_version() {
    let m = manifest();
    for v in [Version::V3, Version::V4] {
        let out = run_hosted(
            "return [cells(), info(), typeOf(cells())]",
            &RunOptions {
                version: v,
                ..RunOptions::default()
            },
            Some(&m),
            &mut TestHost::default(),
        );
        assert_eq!(
            out.result.as_deref(),
            Some("[[1, 2, 3], [\"name\" : \"leek\", \"level\" : 301], 4]")
        );
        let c = compile_v("return [cells(), info()]", v, &m);
        let mut ai = Ai::new(&c, &AiOptions::default()).unwrap();
        let out = ai.run_turn(&mut TestHost::default(), 1_000_000);
        let legacy = v < Version::V4;
        let shapes = |r: &Value| -> Option<(bool, bool)> {
            let items = match r {
                Value::Array(a) => a.to_vec(),
                Value::Legacy(a) => a.values(),
                _ => return None,
            };
            Some((
                matches!(items[0], Value::Legacy(_)),
                matches!(items[1], Value::Legacy(_)),
            ))
        };
        assert_eq!(shapes(&out.result), Some((legacy, legacy)), "{v:?}");
    }
}

#[test]
fn seed_and_ram_are_per_instance() {
    let m = manifest();
    let c = compile_v("return rand()", Version::V4, &m);
    let mut a = Ai::new(
        &c,
        &AiOptions {
            seed: 42,
            ..AiOptions::default()
        },
    )
    .unwrap();
    let mut b = Ai::new(
        &c,
        &AiOptions {
            seed: 42,
            ..AiOptions::default()
        },
    )
    .unwrap();
    let mut host = TestHost::default();
    let x = a.run_turn(&mut host, 1_000_000).result;
    let y = b.run_turn(&mut host, 1_000_000).result;
    assert!(matches!((x, y), (Value::Real(x), Value::Real(y)) if x == y));
    // RAM limit.
    let c = compile_v(
        "global keep = [] for (var i = 0; i < 1000; i++) push(keep, i)",
        Version::V4,
        &m,
    );
    let mut small = Ai::new(
        &c,
        &AiOptions {
            max_ram: 500,
            ..AiOptions::default()
        },
    )
    .unwrap();
    let r = small.run_turn(&mut host, 10_000_000);
    assert_eq!(r.error.map(|e| e.code), Some(ErrorCode::OutOfMemory));
    assert_eq!(c.manifest_hash, Some(m.hash()));
}

#[test]
fn includes_resolve_and_locate() {
    let m = manifest();
    let files: HashMap<&str, &str> = HashMap::from([
        (
            "ai/main",
            "include('lib/util')\nglobal n = 0\nn++\nreturn [n, twice(n), getSourceFile(), getSourceLine()]",
        ),
        (
            "ai/lib/util",
            "include('../const')\nfunction twice(x) {\n  return x * FACTOR + getLife() * 0\n}",
        ),
        ("ai/const", "global FACTOR = 2"),
    ]);
    let mut resolver = |from: &str, path: &str| {
        let name = resolve_relative(from, path);
        files.get(name.as_str()).map(|s| (name, s.to_string()))
    };
    let c = compile_with_includes(
        files["ai/main"],
        &CompileOptions::new().manifest(&m).name("ai/main"),
        &mut resolver,
    );
    assert!(c.is_ok(), "{:?}", c.diagnostics);
    assert_eq!(c.sources.files().len(), 3);
    let mut ai = Ai::new(&c, &AiOptions::default()).unwrap();
    let mut host = TestHost::default();
    for t in 1..=2 {
        let out = ai.run_turn(&mut host, 1_000_000);
        let s = ai
            .with_runtime(&mut host, |h| {
                leekscript_runtime::render::export(h, &out.result)
            })
            .unwrap()
            .to_string_lossy();
        assert_eq!(s, format!("[{t}, {}, \"ai/main\", 4]", 2 * t));
    }
    // Diagnostics in an included file point into it.
    let files: HashMap<&str, &str> = HashMap::from([
        ("main", "include('lib')\ninclude('nope')\nreturn 1"),
        ("lib", "var ok = 1\nreturn getLife(1, 2, 3)"),
    ]);
    let mut resolver = |from: &str, path: &str| {
        let name = resolve_relative(from, path);
        files.get(name.as_str()).map(|s| (name, s.to_string()))
    };
    let c = compile_with_includes(
        files["main"],
        &CompileOptions::new().manifest(&m).name("main"),
        &mut resolver,
    );
    let located: Vec<(String, &str, u32, u32)> = c
        .diagnostics
        .iter()
        .map(|d| {
            let (file, pos) = c.locate(d);
            (d.code.name().to_string(), file, pos.line, pos.column)
        })
        .collect();
    assert!(
        located.contains(&("AI_NOT_EXISTING".into(), "main", 2, 0)),
        "{located:?}"
    );
    assert!(
        located.contains(&("INVALID_PARAMETER_COUNT".into(), "lib", 2, 7)),
        "{located:?}"
    );
}

/// The AI's files as seen at run time: relative to the calling file, like includes.
struct Folder(HashMap<String, String>);

impl FileSource for Folder {
    fn resolve(&self, from: &str, path: &str) -> String {
        resolve_relative(from, path)
    }

    fn read(&self, name: &str) -> Option<String> {
        self.0.get(name).cloned()
    }
}

#[test]
fn file_arguments_literal_and_computed() {
    let m = manifest();
    let files: HashMap<String, String> = [
        ("d/main.leek", ""),
        ("d/b.json", "{\"a\": 1}"),
        ("big.txt", &"x".repeat(65 * 1024)),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    let compile_in = |code: &str| {
        let mut resolver = |from: &str, path: &str| {
            let name = resolve_relative(from, path);
            files.get(&name).map(|t| (name, t.clone()))
        };
        compile_with_includes(
            code,
            &CompileOptions::new().manifest(&m).name("d/main.leek"),
            &mut resolver,
        )
    };
    let run_in = |code: &str| {
        let c = compile_in(code);
        assert!(c.is_ok(), "{:?}", c.diagnostics);
        let mut ai = Ai::new(&c, &AiOptions::default()).unwrap();
        ai.ctx_mut().files = Files::new(std::rc::Rc::new(Folder(files.clone())));
        let mut host = TestHost::default();
        let out = ai.run_turn(&mut host, 10_000_000);
        assert!(out.error.is_none(), "{out:?}");
        let shown = ai
            .with_runtime(&mut host, |h| {
                leekscript_runtime::render::export(h, &out.result)
            })
            .unwrap()
            .to_string_lossy();
        (shown, out.ops)
    };
    let first_error = |c: &Compiled| {
        c.diagnostics
            .iter()
            .find(|d| d.is_error())
            .map(|d| d.code.name())
    };
    // Literal paths (relative to the calling file) are replaced by the text at compile time:
    // no run-time cost beyond the calls'.
    let (shown, literal_ops) = run_in("return [fileRead('b.json'), echoFile('/d/b.json')]");
    assert_eq!(shown, r#"["{"a": 1}", "{"a": 1}"]"#);
    // A computed path is read at run time: C(1000) per new path, then the text's length; the
    // host receives the text.
    let (shown, ops) = run_in("var p = 'b' + '.json'; return [fileRead(p), echoFile(p)]");
    assert_eq!(shown, r#"["{"a": 1}", "{"a": 1}"]"#);
    assert!(ops > literal_ops + 1000 + 8, "{ops} vs {literal_ops}");
    // A missing computed file: a warning, and null for the host in every version.
    let (shown, _) = run_in("var p = 'nope' + '.json'; return echoFile(p)");
    assert_eq!(shown, "null");
    // Missing and oversized literal files are compile errors naming the path.
    for (code, error) in [
        ("return fileRead('nope.json')", ErrorCode::FileNotFound),
        ("return echoFile('nope.json')", ErrorCode::FileNotFound),
        ("return fileRead('/big.txt')", ErrorCode::FileTooLarge),
    ] {
        assert_eq!(first_error(&compile_in(code)), Some(error.name()), "{code}");
    }
    // Without a folder (a lone snippet), every literal path is missing.
    let c = compile("return fileRead('b.json')", &CompileOptions::new());
    assert_eq!(first_error(&c), Some("FILE_NOT_FOUND"));
}
