//! Code lenses: references, overrides, subclasses.

mod common;

use common::{Session, pos};
use lsp_types::request as req;
use lsp_types::*;
use serde_json::json;

const MAIN: &str = r#"include("lib.ls")
class Shape {
	area() { return 0 }
}
class Square extends Shape {
	area() { return 4 }
}
function twice(n) { return n * 2 }
var s = new Square()
debug(twice(s.area()) + twice(1) + helper())
"#;
const LIB: &str = "function helper() { return 1 }\n";

fn lenses(s: &mut Session, rel: &str) -> Vec<(u32, String, usize)> {
    let r = s.request::<req::CodeLensRequest>(CodeLensParams {
        text_document: TextDocumentIdentifier { uri: s.uri(rel) },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let l: Vec<CodeLens> = serde_json::from_value(r).unwrap();
    l.into_iter()
        // Operation cost lenses (no command) aside.
        .filter(|l| l.command.as_ref().is_some_and(|c| !c.command.is_empty()))
        .map(|l| {
            let c = l.command.unwrap();
            assert_eq!(c.command, "leekscript.showReferences");
            let args = c.arguments.unwrap();
            (
                l.range.start.line,
                c.title,
                args[2].as_array().unwrap().len(),
            )
        })
        .collect()
}

#[test]
fn code_lenses() {
    let mut s = Session::start(
        "lens",
        &[("main.ls", MAIN), ("lib.ls", LIB)],
        json!({ "version": 4 }),
    );
    let l = lenses(&mut s, "main.ls");
    let line = |needle: &str| pos(MAIN, needle, 0, 0).line;
    let has = |l: &[(u32, String, usize)], at: u32, title: &str, n: usize| {
        l.iter().any(|(a, t, k)| *a == at && t == title && *k == n)
    };
    assert!(has(&l, line("function twice"), "2 references", 2), "{l:?}");
    assert!(has(&l, line("class Shape"), "1 reference", 1), "{l:?}");
    assert!(has(&l, line("class Shape"), "1 subclass", 1), "{l:?}");
    assert!(
        has(&l, line("area() { return 0"), "overridden by 1", 1),
        "{l:?}"
    );
    assert!(
        has(&l, line("area() { return 4"), "overrides Shape.area", 1),
        "{l:?}"
    );
    assert!(has(&l, line("var s"), "1 reference", 1), "{l:?}");
    // In an included file: references from the including one.
    let l = lenses(&mut s, "lib.ls");
    assert_eq!(l, vec![(0, "1 reference".to_string(), 1)]);
    // Turned off.
    s.configure(json!({ "codeLens": false }));
    assert!(lenses(&mut s, "main.ls").is_empty());
    s.shutdown();
}
