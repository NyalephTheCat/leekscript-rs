//! Inlay hints: variable types, parameter names, return types, and their settings.

mod common;

use common::{Session, pos};
use lsp_types::request as req;
use lsp_types::*;
use serde_json::{Value, json};

const MAIN: &str = r#"function area(width, height) {
	return width * height
}
function label(n) { if (n > 2) { return "big" } return "small" }
class Cell {
	integer id
	constructor(id) { this.id = id }
	dist(other, width) { return 1 }
}
var w = 3
var a = area(w, 4)
var s = "x"
var c = new Cell(7)
var height = 2
area(10, height)
c.dist(c, 4)
var f = (integer x) => x + 1
var arr = [1, 2]
for (var i in arr) { debug(i) }
debug(getLife(1) + label(2))
"#;

const MANIFEST: &str = r#"{"name": "test", "version": "1",
  "functions": [{"id": 1, "name": "getLife", "params": [{"name": "entity", "type": "integer"}],
                 "return": "integer", "cost": 1}],
  "constants": []}"#;

fn hints(s: &mut Session) -> Vec<(Position, String)> {
    let r = s.request::<req::InlayHintRequest>(InlayHintParams {
        text_document: TextDocumentIdentifier {
            uri: s.uri("main.ls"),
        },
        range: Range::new(Position::new(0, 0), Position::new(100, 0)),
        work_done_progress_params: Default::default(),
    });
    r.as_array()
        .unwrap()
        .iter()
        .map(|h: &Value| {
            (
                serde_json::from_value(h["position"].clone()).unwrap(),
                h["label"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn has(h: &[(Position, String)], at: Position, label: &str) -> bool {
    h.iter().any(|(p, l)| *p == at && l == label)
}

#[test]
fn inlay_hints() {
    let mut s = Session::start(
        "inlay",
        &[("main.ls", MAIN), (".leekscript/manifest.json", MANIFEST)],
        json!({ "version": 4 }),
    );
    let h = hints(&mut s);
    // Variable types.
    assert!(has(&h, pos(MAIN, "w = 3", 0, 1), ": integer"), "{h:?}");
    assert!(has(&h, pos(MAIN, "s = \"x\"", 0, 1), ": string"), "{h:?}");
    assert!(has(&h, pos(MAIN, "c = new", 0, 1), ": Cell"), "{h:?}");
    // Parameter names, not when the argument names the parameter.
    assert!(has(&h, pos(MAIN, "w, 4)", 0, 0), "width:"), "{h:?}");
    assert!(has(&h, pos(MAIN, "4)", 0, 0), "height:"), "{h:?}");
    assert!(has(&h, pos(MAIN, "10, height", 0, 0), "width:"), "{h:?}");
    assert!(!has(&h, pos(MAIN, "10, height", 0, 4), "height:"), "{h:?}");
    assert!(has(&h, pos(MAIN, "7)", 0, 0), "id:"), "constructor: {h:?}");
    assert!(has(&h, pos(MAIN, "c, 4)", 0, 0), "other:"), "method: {h:?}");
    assert!(
        has(&h, pos(MAIN, "1) + label", 0, 0), "entity:"),
        "host: {h:?}"
    );
    // Return types of functions and lambdas without a declared one.
    assert!(has(&h, pos(MAIN, ") { if (n", 0, 1), "-> string"), "{h:?}");
    assert!(has(&h, pos(MAIN, "=> x + 1", 0, 0), "-> integer"), "{h:?}");
    // Loop variables get the element type of what they iterate.
    assert!(has(&h, pos(MAIN, "i in arr", 0, 1), ": integer"), "{h:?}");

    // Settings turn each kind off.
    s.configure(json!({ "inlayHints": {
        "variableTypes": { "enabled": false },
        "parameterNames": { "suppressWhenArgumentMatchesName": false },
        "returnTypes": { "enabled": false }
    }}));
    let h = hints(&mut s);
    assert!(!h.iter().any(|(_, l)| l.starts_with(": ")), "{h:?}");
    assert!(!h.iter().any(|(_, l)| l.starts_with("->")), "{h:?}");
    assert!(has(&h, pos(MAIN, "10, height", 0, 4), "height:"), "{h:?}");
    s.configure(json!({ "inlayHints": { "parameterNames": { "enabled": false } } }));
    assert!(!hints(&mut s).iter().any(|(_, l)| l.ends_with(':')));
    s.shutdown();
}
