//! Operation costs: estimates and profiled costs in code lenses, costly host functions in
//! loops.

mod common;

use common::{Session, pos};
use lsp_types::request as req;
use lsp_types::*;
use serde_json::json;

const MANIFEST: &str = r#"{"name": "test", "version": "1",
  "functions": [{"id": 1, "name": "getCellToUseChip", "params": [{"name": "chip", "type": "integer"},
                 {"name": "entity", "type": "integer"}], "return": "integer", "cost": 38080},
                {"id": 2, "name": "getLife", "params": [], "return": "integer", "cost": 15}],
  "constants": []}"#;

const MAIN: &str = "function sq(x) {\n\treturn x * x\n}\nfunction total(n) {\n\tvar s = 0\n\tfor (var i = 0; i < n; i++) {\n\t\ts += sq(i) + getLife()\n\t}\n\treturn s\n}\nclass K {\n\tm() { return getLife() / 2 }\n}\nfor (var i = 0; i < 3; i++) {\n\tvar c = getCellToUseChip(1, i)\n\tvar f = function() { return getCellToUseChip(1, 2) }\n}\ndebug(total(3) + new K().m())\n";

fn cost_lenses(s: &mut Session) -> Vec<(u32, String)> {
    let r = s.request::<req::CodeLensRequest>(CodeLensParams {
        text_document: TextDocumentIdentifier {
            uri: s.uri("main.ls"),
        },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let l: Vec<CodeLens> = serde_json::from_value(r).unwrap();
    l.into_iter()
        .filter_map(|l| {
            let c = l.command?;
            c.command
                .is_empty()
                .then_some((l.range.start.line, c.title))
        })
        .collect()
}

#[test]
fn operation_costs() {
    let mut s = Session::start(
        "costs",
        &[("main.ls", MAIN), (".leekscript/manifest.json", MANIFEST)],
        json!({ "version": 4 }),
    );
    let line = |needle: &str| pos(MAIN, needle, 0, 0).line;
    let l = cost_lenses(&mut s);
    assert!(
        l.contains(&(line("function sq"), "≈ 2 ops per call".into())),
        "{l:?}"
    );
    // `var s = 0` (1), the loop: `i < n` 1, `i++` 1, `s += …` 1, `sq(i)` 1 + 2, `+` 1,
    // `getLife()` 15.
    assert!(
        l.contains(&(
            line("function total"),
            "≈ 1 ops + 22 per loop iteration".into()
        )),
        "{l:?}"
    );
    assert!(
        l.contains(&(line("m() {"), "≈ 20 ops per call".into())),
        "{l:?}"
    );

    // A costly host function in a loop (not in the function created there).
    s.open("main.ls");
    let d = s.diagnostics("main.ls");
    let costly: Vec<u32> = d
        .iter()
        .filter(|d| d.code == Some(NumberOrString::String("COSTLY_CALL_IN_LOOP".into())))
        .map(|d| d.range.start.line)
        .collect();
    assert_eq!(costly, vec![line("var c = getCellToUseChip")]);

    // A profile replaces the estimates.
    let root = s.path("");
    let root = std::fs::canonicalize(&root).unwrap();
    let profile = json!({
        "root": root, "total": 1000, "files": ["main.ls"],
        "functions": [
            { "name": "sq", "file": 0, "line": 2, "calls": 3, "self": 6, "inclusive": 6 },
            { "name": "K.m", "file": 0, "line": 12, "calls": 1, "self": 20, "inclusive": 20 }
        ],
        "lines": []
    });
    let file = root.join("profile.json");
    std::fs::write(&file, profile.to_string()).unwrap();
    s.request::<req::ExecuteCommand>(ExecuteCommandParams {
        command: "leekscript.server.loadProfile".into(),
        arguments: vec![json!(file)],
        work_done_progress_params: Default::default(),
    });
    let l = cost_lenses(&mut s);
    assert!(
        l.contains(&(
            line("function sq"),
            "profiled: 6 ops (0.6%) in 3 calls · 2 per call".into()
        )),
        "{l:?}"
    );
    assert!(
        l.contains(&(
            line("m() {"),
            "profiled: 20 ops (2.0%) in 1 call · 20 per call".into()
        )),
        "{l:?}"
    );
    // Not run: still estimated.
    assert!(
        l.iter()
            .any(|(at, t)| *at == line("function total") && t.starts_with('≈')),
        "{l:?}"
    );
    // A `lab profile --out` report (file names, no root: given by the editor).
    let report = json!({
        "total_ops": 500,
        "functions": [{ "name": "total", "kind": "function", "file": "main.ls", "line": 5,
                        "calls": 2, "self_ops": 40, "inclusive_ops": 50 }],
        "lines": []
    });
    std::fs::write(&file, report.to_string()).unwrap();
    s.request::<req::ExecuteCommand>(ExecuteCommandParams {
        command: "leekscript.server.loadProfile".into(),
        arguments: vec![json!(file), json!(root)],
        work_done_progress_params: Default::default(),
    });
    let l = cost_lenses(&mut s);
    assert!(
        l.contains(&(
            line("function total"),
            "profiled: 50 ops (10.0%) in 2 calls · 25 per call".into()
        )),
        "{l:?}"
    );
    s.request::<req::ExecuteCommand>(ExecuteCommandParams {
        command: "leekscript.server.clearProfiles".into(),
        arguments: vec![],
        work_done_progress_params: Default::default(),
    });
    assert!(cost_lenses(&mut s).iter().all(|(_, t)| t.starts_with('≈')));
    s.shutdown();
}
