//! The editor's own diagnostics (unused declarations, unreachable code, hidden names,
//! documentation parameters, circular includes), across the files of a program.

mod common;

use common::{Session, pos};
use lsp_types::*;
use serde_json::json;

const MAIN: &str = r#"include("lib.ls")
include("a.ls")
global g = 1
global unusedGlobal = 2
function helper() { return 1 }
function lonely() { return 2 }
class Unused {}
class Unused2 {}
class Pt {
	integer px = 0
	constructor(px) { this.px = px }
	move(px) { return px }
}
/**
 * Adds.
 * @param x The first.
 * @param zz Not a parameter.
 */
function add(x, y) {
	var unusedLocal = 3
	var Unused2 = 4
	var l = (x) => x
	debug(l(Unused2))
	while (true) { if (x) { return g } return y }
	debug("never")
}
debug(add(1, 2) + libFn() + aFn())
"#;

const LIB: &str = "function libFn() { return 1 }\nfunction libUnused(p) { return 2 }\n";
const A: &str = "include(\"b.ls\")\nfunction aFn() { return bFn() }\n";
const B: &str = "include(\"a.ls\")\nfunction bFn() { return 1 }\n";

fn codes(d: &[Diagnostic]) -> Vec<(String, u32, u32)> {
    let mut v: Vec<(String, u32, u32)> = d
        .iter()
        .filter_map(|d| match &d.code {
            Some(NumberOrString::String(c)) => {
                Some((c.clone(), d.range.start.line, d.range.start.character))
            }
            _ => None,
        })
        .collect();
    v.sort();
    v
}

fn has(d: &[(String, u32, u32)], code: &str, p: Position) -> bool {
    d.iter()
        .any(|(c, l, ch)| c == code && *l == p.line && *ch == p.character)
}

#[test]
fn editor_diagnostics() {
    let mut s = Session::start(
        "lints",
        &[("main.ls", MAIN), ("lib.ls", LIB), ("a.ls", A), ("b.ls", B)],
        json!({ "version": 4 }),
    );
    let d = codes(&s.diagnostics("main.ls"));
    let at = |needle: &str| pos(MAIN, needle, 0, 0);
    assert!(has(&d, "UNUSED_VARIABLE", at("unusedGlobal")), "{d:?}");
    assert!(has(&d, "UNUSED_VARIABLE", at("unusedLocal")), "{d:?}");
    assert!(has(&d, "UNUSED_FUNCTION", at("lonely")), "{d:?}");
    assert!(has(&d, "UNUSED_CLASS", at("Unused")), "{d:?}");
    assert!(
        has(&d, "SHADOWED_NAME", pos(MAIN, "Unused2 = 4", 0, 0)),
        "class: {d:?}"
    );
    assert!(
        has(&d, "SHADOWED_NAME", pos(MAIN, "x) => x", 0, 0)),
        "outer: {d:?}"
    );
    assert!(
        has(&d, "SHADOWED_NAME", pos(MAIN, "px) { return", 0, 0)),
        "field: {d:?}"
    );
    assert!(
        !has(&d, "SHADOWED_NAME", pos(MAIN, "px) { this", 0, 0)),
        "ctor: {d:?}"
    );
    assert!(has(&d, "UNREACHABLE_CODE", at("debug(\"never\")")), "{d:?}");
    assert!(has(&d, "DOC_UNKNOWN_PARAM", at("zz Not")), "{d:?}");
    assert!(
        has(&d, "DOC_MISSING_PARAM", pos(MAIN, "y) {", 0, 0)),
        "{d:?}"
    );
    // `helper` is used nowhere either.
    assert!(has(&d, "UNUSED_FUNCTION", at("helper")), "{d:?}");
    // Across files: a library function used by main is not reported, an unused one is, and
    // so is its unused parameter.
    let l = codes(&s.diagnostics("lib.ls"));
    assert!(
        has(&l, "UNUSED_FUNCTION", pos(LIB, "libUnused", 0, 0)),
        "{l:?}"
    );
    assert!(
        !has(&l, "UNUSED_FUNCTION", pos(LIB, "libFn", 0, 0)),
        "{l:?}"
    );
    assert!(has(&l, "UNUSED_PARAMETER", pos(LIB, "p)", 0, 0)), "{l:?}");
    // Its quick fix renames it.
    let diag = s
        .diagnostics("lib.ls")
        .into_iter()
        .find(|d| d.code == Some(NumberOrString::String("UNUSED_PARAMETER".into())))
        .unwrap();
    let r = s.request::<lsp_types::request::CodeActionRequest>(CodeActionParams {
        text_document: TextDocumentIdentifier {
            uri: s.uri("lib.ls"),
        },
        range: diag.range,
        context: CodeActionContext {
            diagnostics: vec![diag],
            only: None,
            trigger_kind: None,
        },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    assert!(r.to_string().contains("Rename to `_p`"), "{r}");
    // Circular includes, on both include statements.
    let a = codes(&s.diagnostics("a.ls"));
    assert!(has(&a, "CIRCULAR_INCLUDE", Position::new(0, 0)), "{a:?}");
    let b = codes(&s.diagnostics("b.ls"));
    assert!(has(&b, "CIRCULAR_INCLUDE", Position::new(0, 0)), "{b:?}");
    // Unused things are faded hints; the rest are warnings.
    let full = s.diagnostics("main.ls");
    let unreachable = full
        .iter()
        .find(|d| d.code == Some(NumberOrString::String("UNREACHABLE_CODE".into())))
        .unwrap();
    assert_eq!(unreachable.tags, Some(vec![DiagnosticTag::UNNECESSARY]));
    let shadow = full
        .iter()
        .find(|d| d.code == Some(NumberOrString::String("SHADOWED_NAME".into())))
        .unwrap();
    assert_eq!(shadow.severity, Some(DiagnosticSeverity::WARNING));

    // Turned off: only the official diagnostics stay.
    s.configure(json!({ "extraDiagnostics": false }));
    let d = codes(&s.diagnostics("main.ls"));
    assert!(d.is_empty(), "{d:?}");
    s.shutdown();
}

#[test]
fn strict_mode_keeps_official_unused_warnings() {
    let src = "function f(a) { var x = 1; return a }\nclass K {}\ndebug(f(1))\n";
    let mut s = Session::start(
        "lints-strict",
        &[("main.ls", src)],
        json!({ "version": 4, "strict": true }),
    );
    let d = s.diagnostics("main.ls");
    let unused: Vec<_> = d
        .iter()
        .filter(|d| d.code == Some(NumberOrString::String("UNUSED_VARIABLE".into())))
        .collect();
    assert_eq!(unused.len(), 1, "{d:?}");
    assert_eq!(unused[0].severity, Some(DiagnosticSeverity::WARNING));
    assert!(codes(&d).iter().any(|c| c.0 == "UNUSED_CLASS"), "{d:?}");
    s.shutdown();
}
