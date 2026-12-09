//! The JSON layer reproduces the Rust APIs exactly: each response is compared with a direct
//! call of the toolchain.

use std::collections::BTreeMap;

use leekscript_host::{ConstValue, FnId, HostConstant, HostFunction, HostManifest, HostType};
use leekscript_json::{
    AiRequest, AiSession, CheckRequest, FormatRequest, ParseRequest, RunRequest, check,
    diagnostic_json, format, log_json, parse, run, runtime_error_json,
};
use leekscript_syntax::{ParseOptions, SourceMap, Version, resolve_relative};
use leekscript_vm::{
    Ai, AiOptions, CompileOptions, NoHost, RunOptions, SNIPPET_NAME, compile_with_includes,
};

const SNIPPETS: &[&str] = &[
    "var a = [1, 2]\nreturn a + [3]",
    "debug('x')\ndebugW(1.5)\ndebugE([1, 'a'])\nreturn {a: 1}",
    "var i = 0\nwhile (true) { i++ }",
    "function f(n) { return f(n + 1) }\nreturn f(0)",
    "return )",
    "var x = unknownName\nreturn x",
    "return [rand(), randInt(1, 100), arraySort([3, 1, 2])]",
    "class A { x = 1 m() { return this.x + 1 } }\nreturn new A().m()",
    "return ANSWER + tick(1)",
];

fn manifest() -> HostManifest {
    let mut m = HostManifest::new("test", "1");
    m.functions.push(
        HostFunction::new(FnId(1), "tick", HostType::Int)
            .param("n", HostType::Int)
            .cost(3),
    );
    m.constants
        .push(HostConstant::new("ANSWER", ConstValue::Int(41)));
    m
}

#[test]
fn run_matches_vm() {
    let manifest = manifest();
    for (i, source) in SNIPPETS.iter().enumerate() {
        for m in [None, Some(&manifest)] {
            let request = RunRequest {
                source: (*source).to_owned(),
                max_ops: 100_000,
                max_depth: 100,
                seed: i as i64,
                manifest: m.cloned(),
                ..RunRequest::default()
            };
            let options = RunOptions {
                max_ops: 100_000,
                max_depth: 100,
                seed: i as i64,
                ..RunOptions::default()
            };
            let ours = run(&request).unwrap();
            let theirs = leekscript_vm::run_hosted(source, &options, m, &mut NoHost);
            let sources = SourceMap::single(SNIPPET_NAME, source);
            assert_eq!(ours.result, theirs.result, "{source}");
            assert_eq!(ours.ops, theirs.ops, "{source}");
            assert_eq!(ours.ram, theirs.ram, "{source}");
            assert_eq!(
                ours.error,
                theirs.error.as_ref().map(runtime_error_json),
                "{source}"
            );
            assert_eq!(
                ours.logs,
                theirs.logs.iter().map(log_json).collect::<Vec<_>>()
            );
            assert_eq!(
                ours.diagnostics,
                theirs
                    .diagnostics
                    .iter()
                    .map(|d| diagnostic_json(&sources, d))
                    .collect::<Vec<_>>()
            );
        }
    }
    // Without a manifest the plain `run` is the same call.
    let plain = leekscript_vm::run(SNIPPETS[0], &RunOptions::default());
    let ours = run(&RunRequest {
        source: SNIPPETS[0].to_owned(),
        ..RunRequest::default()
    })
    .unwrap();
    assert_eq!(ours.result, plain.result);
    assert_eq!(ours.ops, plain.ops);
}

fn files() -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "lib/u.leek".to_owned(),
            "include('../w.leek')\nfunction f() { return g() + nope }".to_owned(),
        ),
        ("w.leek".to_owned(), "function g() { return 1 }".to_owned()),
    ])
}

#[test]
fn check_and_parse_match_compiler() {
    let manifest = manifest();
    let files = files();
    let source =
        "include('lib/u.leek')\ninclude('none.leek')\nvar é = 1 return f() + tick() + ANSWER";
    for m in [None, Some(&manifest)] {
        for version in 1..=5 {
            let ours = check(&CheckRequest {
                source: source.to_owned(),
                name: "main.leek".to_owned(),
                files: files.clone(),
                version,
                strict: version == 5,
                manifest: m.cloned(),
            })
            .unwrap();
            let options = CompileOptions {
                version: Version::from_number(version).unwrap(),
                strict: version == 5,
                manifest: m,
                name: "main.leek",
            };
            let compiled =
                compile_with_includes(source, &options, &mut |from: &str, path: &str| {
                    let name = resolve_relative(from, path);
                    files.get(&name).map(|t| (name, t.clone()))
                });
            assert_eq!(ours.ok, compiled.is_ok());
            assert_eq!(ours.files.len(), compiled.sources.files().len());
            assert_eq!(ours.diagnostics.len(), compiled.diagnostics.len());
            for (o, d) in ours.diagnostics.iter().zip(&compiled.diagnostics) {
                let (file, pos) = compiled.locate(d);
                assert_eq!(o.code, d.code.name());
                assert_eq!(o.params, d.params);
                assert_eq!(o.file, file);
                assert_eq!((o.line, o.column), (pos.line, pos.column));
                let text = compiled
                    .sources
                    .file_text(ours.files.iter().position(|f| *f == o.file).unwrap());
                assert!(o.start <= o.end && o.end <= text.len());
            }
            let parsed = parse(&ParseRequest {
                source: source.to_owned(),
                name: "main.leek".to_owned(),
                files: files.clone(),
                version,
                strict: false,
            })
            .unwrap();
            let p = leekscript_syntax::parse_with_includes(
                "main.leek",
                source,
                &ParseOptions {
                    version: Version::from_number(version).unwrap(),
                    ..ParseOptions::default()
                },
                &mut |from: &str, path: &str| {
                    let name = resolve_relative(from, path);
                    files.get(&name).map(|t| (name, t.clone()))
                },
            );
            assert_eq!(
                parsed.diagnostics,
                p.parsed
                    .diagnostics
                    .iter()
                    .map(|d| diagnostic_json(&p.sources, d))
                    .collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn format_matches_formatter() {
    for source in [
        "var a=1+2 // sum\nif(a>2){return a}",
        "while(true){break}",
        "var = 1",
    ] {
        let ours = format(&FormatRequest {
            source: source.to_owned(),
            ..FormatRequest::default()
        });
        let theirs = leekscript_fmt::format(source, &leekscript_fmt::Config::default());
        match (ours, theirs) {
            (Ok(o), Ok(t)) => assert_eq!(o.formatted, t),
            (Err(o), Err(t)) => assert_eq!(o.message, t.to_string()),
            (o, t) => panic!("{source}: {o:?} vs {t:?}"),
        }
    }
}

#[test]
fn ai_session_matches_ai() {
    let source = "global n = 0\nn++\ndebug(n)\nif (n == 3) { while (true) {} }\nreturn [n, rand()]";
    let (session, check) = AiSession::new(&AiRequest {
        source: source.to_owned(),
        seed: 7,
        ..AiRequest::default()
    })
    .unwrap();
    assert!(check.ok);
    let mut session = session.unwrap();
    let compiled = leekscript_vm::compile(source, &CompileOptions::new());
    let mut ai = Ai::new(
        &compiled,
        &AiOptions {
            seed: 7,
            ..AiOptions::default()
        },
    )
    .unwrap();
    for _ in 0..5 {
        let ours = session.run_turn(50_000);
        let theirs = ai.run_turn(&mut NoHost, 50_000);
        assert_eq!(ours.ops, theirs.ops);
        assert_eq!(ours.error, theirs.error.as_ref().map(runtime_error_json));
        assert_eq!(ours.trace, theirs.trace);
        assert_eq!(
            ours.logs[..theirs.logs.len()],
            theirs.logs.iter().map(log_json).collect::<Vec<_>>()[..]
        );
        if theirs.error.is_none() {
            ai.ctx_mut().ops.set_limit(i64::MAX / 2);
            let rendered = ai
                .with_runtime(&mut NoHost, |h| {
                    leekscript_runtime::render::export(h, &theirs.result)
                })
                .unwrap();
            assert_eq!(ours.result, Some(rendered.to_string_lossy()));
        } else {
            assert_eq!(ours.result, None);
        }
    }
}

#[test]
fn bad_requests() {
    use leekscript_json::{ErrorKind, check_json, run_json};
    assert_eq!(
        run_json("{\"source\": 1}").unwrap_err().kind,
        ErrorKind::BadRequest
    );
    assert_eq!(
        check_json("{\"version\": 0}").unwrap_err().kind,
        ErrorKind::BadRequest
    );
    let dup = r#"{"manifest": {"name": "m", "version": "1", "functions": [
        {"id": 1, "name": "a"}, {"id": 1, "name": "b"}]}}"#;
    assert_eq!(check_json(dup).unwrap_err().kind, ErrorKind::BadRequest);
}
