//! The lsx language features in the language server: diagnostics, hover and go to
//! definition through the rewrites (comprehensions, variants, inlined prelude methods).

mod common;

use common::{Session, pos, tdp};
use lsp_types::request as req;
use lsp_types::*;
use serde_json::json;

const MAIN: &str = r#"import { Shape, Circle } from "shapes"
interface Named { name() }
class Sq implements Named { name() { return "sq" } }
@extension function total(Array a) { var s = 0; for (var x in a) s += x; return s }
function half(integer n) -> Result {
	if (n % 2 == 1) return Err("odd")
	return Ok(n \ 2)
}
function quarter(integer n) -> Result {
	var h = half(n)?
	return half(h)
}
var xs = [1, 2, 3]
var [a, b] = [4, 5]
var evens = [x * x for x in xs if x % 2 == 0]
var piped = xs |> total
Option o = Some(1)
var c = Circle(2)
var area = c.area()
var q = quarter(8).unwrapOr(0)
debug([a, b, evens, piped, xs.total(), o.unwrapOr(0), area, q, new Sq().name()])
"#;
const SHAPES: &str = r#"export enum Shape {
	Circle(r), Rect(w, h)
	area() { return match (this) { Circle(r) -> 3 * r * r, Rect(w, h) -> w * h } }
}
"#;
const BAD: &str = "enum S { A(x), B }\nvar s = A(1)\ndebug(match (s) { A(v) -> v })\n";

#[test]
fn lsx_features_in_the_server() {
    let files = vec![
        ("proj/.git/HEAD", "ref: refs/heads/main\n"),
        ("proj/main.lsx", MAIN),
        ("proj/shapes.lsx", SHAPES),
        ("proj/bad.lsx", BAD),
    ];
    let mut s = Session::start_closed("lsxf", &files, json!({}));
    s.open("proj/main.lsx");
    s.open("proj/shapes.lsx");
    s.open("proj/bad.lsx");
    // Interfaces, extensions, `?`, destructuring, comprehensions, pipelines, Option/Result,
    // imported variants: no error.
    let errors = |d: Vec<Diagnostic>| -> Vec<Diagnostic> {
        d.into_iter()
            .filter(|d| d.severity == Some(DiagnosticSeverity::ERROR))
            .collect()
    };
    let d = errors(s.diagnostics("proj/main.lsx"));
    assert!(d.is_empty(), "{d:?}");
    let d = errors(s.diagnostics("proj/shapes.lsx"));
    assert!(d.is_empty(), "{d:?}");
    // An lsx error at its place: the non-exhaustive match.
    let d = s.diagnostics("proj/bad.lsx");
    assert_eq!(d.len(), 1, "{d:?}");
    assert!(d[0].message.contains("misses B"), "{d:?}");
    assert_eq!(d[0].range.start, Position::new(2, 6));
    // Hover: a comprehension's variable, its loop variable, a `?` result.
    let h = s.hover("proj/main.lsx", pos(MAIN, "evens", 0, 0));
    assert!(h.contains("var evens: Array"), "{h}");
    let h = s.hover("proj/main.lsx", pos(MAIN, "x * x", 0, 0));
    assert!(h.contains("var x"), "{h}");
    let h = s.hover("proj/main.lsx", pos(MAIN, "h =", 0, 0));
    assert!(h.contains("var h"), "{h}");
    // Go to definition: an enum method, a prelude method (inlined), an imported variant
    // (built into an array), an extension method.
    let mut goto = |needle: &str| -> String {
        s.request::<req::GotoDefinition>(GotoDefinitionParams {
            text_document_position_params: tdp(&s.uri("proj/main.lsx"), pos(MAIN, needle, 0, 0)),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        })
        .to_string()
    };
    let r = goto("area()");
    assert!(r.contains("shapes.lsx") && r.contains(r#""line":2"#), "{r}");
    let r = goto("unwrapOr(0), area");
    assert!(r.contains("prelude.lsx"), "{r}");
    let r = goto("Circle(2)");
    assert!(r.contains("shapes.lsx") && r.contains(r#""line":1"#), "{r}");
    let r = goto("total()");
    assert!(r.contains("main.lsx") && r.contains(r#""line":3"#), "{r}");
    let r = goto("quarter(8)");
    assert!(r.contains("main.lsx") && r.contains(r#""line":8"#), "{r}");
    s.shutdown();
}
