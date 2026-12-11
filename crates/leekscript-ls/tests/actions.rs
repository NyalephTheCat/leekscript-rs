//! Code actions: quick fixes and refactorings, applied to the text.

mod common;

use common::{Session, apply, pos};
use lsp_types::request as req;
use lsp_types::*;
use serde_json::{Value, json};

/// The code actions at a range with the file's diagnostics in it as context.
fn actions(s: &mut Session, rel: &str, range: Range) -> Vec<Value> {
    let diags: Vec<Diagnostic> = s
        .diagnostics(rel)
        .into_iter()
        .filter(|d| d.range.start <= range.end && range.start <= d.range.end)
        .collect();
    let r = s.request::<req::CodeActionRequest>(CodeActionParams {
        text_document: TextDocumentIdentifier { uri: s.uri(rel) },
        range,
        context: CodeActionContext {
            diagnostics: diags,
            only: None,
            trigger_kind: None,
        },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    r.as_array().cloned().unwrap_or_default()
}

/// Applies the action whose title starts with `title` to `text`.
fn run(s: &Session, rel: &str, list: &[Value], title: &str, text: &str) -> String {
    let a = list
        .iter()
        .find(|a| a["title"].as_str().unwrap().starts_with(title))
        .unwrap_or_else(|| {
            let titles: Vec<&str> = list.iter().map(|a| a["title"].as_str().unwrap()).collect();
            panic!("no `{title}` in {titles:?}")
        });
    let edits: Vec<TextEdit> =
        serde_json::from_value(a["edit"]["changes"][s.uri(rel).as_str()].clone()).unwrap();
    apply(text, &edits)
}

fn titles(list: &[Value]) -> Vec<String> {
    list.iter()
        .map(|a| a["title"].as_str().unwrap().to_string())
        .collect()
}

fn at(text: &str, needle: &str) -> Range {
    let p = pos(text, needle, 0, 0);
    Range::new(p, p)
}

fn sel(text: &str, needle: &str) -> Range {
    let p = pos(text, needle, 0, 0);
    Range::new(p, Position::new(p.line, p.character + needle.len() as u32))
}

const FIXES: &str = "include(\"lib.ls\")
function used() { return 1 }
function unusedFn() { return 2 }
function f(p) {
\tvar unused = 1
\tvar keep = used()
\treturn 0
}
debug(f(1))
debug(helper())
";
const LIB: &str = "function libOnly() { return 3 }\n";
const OTHER: &str = "function helper() { return 4 }\n";
const SEMI: &str = "var t = 0\nfor (var i = 0 i < 3; i++) { t += i }\n";

#[test]
fn quick_fixes() {
    let mut s = Session::start(
        "actions-fix",
        &[
            ("main.ls", FIXES),
            ("lib.ls", LIB),
            ("other.ls", OTHER),
            ("semi.ls", SEMI),
        ],
        json!({ "version": 4, "strict": true }),
    );
    // Missing `;` in a `for` header.
    let a = actions(
        &mut s,
        "semi.ls",
        Range::new(Position::new(1, 0), Position::new(1, 40)),
    );
    let fixed = run(&s, "semi.ls", &a, "Insert missing `;`", SEMI);
    assert_eq!(fixed, "var t = 0\nfor (var i = 0; i < 3; i++) { t += i }\n");

    // Unused variables: removed, or the value kept when it has effects; parameters renamed.
    let a = actions(&mut s, "main.ls", sel(FIXES, "unused = 1"));
    let t = run(&s, "main.ls", &a, "Remove unused variable `unused`", FIXES);
    assert!(
        !t.contains("var unused") && t.contains("function f(p) {\n\tvar keep"),
        "{t}"
    );
    let a = actions(&mut s, "main.ls", sel(FIXES, "keep"));
    let t = run(&s, "main.ls", &a, "Remove `keep`, keep its value", FIXES);
    assert!(t.contains("\tused()\n"), "{t}");
    let a = actions(&mut s, "main.ls", sel(FIXES, "p)"));
    let t = run(&s, "main.ls", &a, "Rename to `_p`", FIXES);
    assert!(t.contains("function f(_p)"), "{t}");
    // Unused function.
    let a = actions(&mut s, "main.ls", sel(FIXES, "unusedFn"));
    let t = run(
        &s,
        "main.ls",
        &a,
        "Remove unused function `unusedFn`",
        FIXES,
    );
    assert!(
        !t.contains("unusedFn") && t.contains("function used()"),
        "{t}"
    );
    // Unused include: a hint, and its removal.
    let d = s.diagnostics("main.ls");
    assert!(
        d.iter().any(
            |d| d.code == Some(NumberOrString::String("UNUSED_INCLUDE".into()))
                && d.range.start.line == 0
        ),
        "{d:?}"
    );
    let a = actions(&mut s, "main.ls", at(FIXES, "include"));
    let t = run(&s, "main.ls", &a, "Remove unused include", FIXES);
    assert!(t.starts_with("function used()"), "{t}");
    // Unknown name declared in another file: add its include after the others.
    let a = actions(&mut s, "main.ls", sel(FIXES, "helper"));
    let t = run(&s, "main.ls", &a, "Add `include(\"other.ls\")`", FIXES);
    assert!(
        t.starts_with("include(\"lib.ls\")\ninclude(\"other.ls\")\nfunction used"),
        "{t}"
    );
    s.shutdown();
}

const REFACTOR: &str = "function size(a, b) {
\tvar n = 3
\treturn (a + b) * n
}
function steps() {
\tvar total = 0
\tvar x = 2
\ttotal += x
\ttotal *= 2
\treturn total
}
var sum = 0
for (var i = 0; i < 10; i++) {
\tsum += i
}
for (var j = 1; j <= sum; j++) {
\tdebug(j)
}
var k = 2
if (k == 1) {
\tdebug(\"one\")
} else if (k == 2 || k == 3) {
\tdebug(\"few\")
} else {
\tdebug(\"many\")
}
";

#[test]
fn refactorings() {
    let mut s = Session::start(
        "actions-refactor",
        &[("main.ls", REFACTOR)],
        json!({ "version": 4 }),
    );
    let r = REFACTOR;
    // Write the inferred types.
    let a = actions(&mut s, "main.ls", at(r, "n = 3"));
    assert_eq!(
        run(&s, "main.ls", &a, "Declare the type `integer`", r)
            .lines()
            .nth(1),
        Some("\tinteger n = 3")
    );
    let a = actions(&mut s, "main.ls", at(r, "steps"));
    let t = run(&s, "main.ls", &a, "Declare the return type `integer`", r);
    assert!(t.contains("function steps() -> integer {"), "{t}");

    // Extract a variable.
    let a = actions(&mut s, "main.ls", sel(r, "a + b"));
    let t = run(&s, "main.ls", &a, "Extract into variable", r);
    assert!(
        t.contains("\tvar value = a + b\n\treturn (value) * n"),
        "{t}"
    );

    // Extract statements into a function: `x` is read, `total` assigned (not extractable),
    // so extract the two lines that only read.
    let start = pos(r, "\tvar x = 2", 0, 1);
    let end = pos(r, "\ttotal += x", 0, 0);
    let a = actions(&mut s, "main.ls", Range::new(start, end));
    let t = run(&s, "main.ls", &a, "Extract into function `extracted`", r);
    assert!(
        t.contains("function extracted() {\n\tvar x = 2\n\treturn x\n}\n\nfunction steps()"),
        "{t}"
    );
    assert!(t.contains("\tvar x = extracted()\n\ttotal += x"), "{t}");
    // An expression into a function with its inputs as parameters.
    let a = actions(&mut s, "main.ls", sel(r, "a + b"));
    let t = run(&s, "main.ls", &a, "Extract expression into function", r);
    assert!(
        t.contains("function extracted(a, b) {\n\treturn a + b\n}"),
        "{t}"
    );
    assert!(t.contains("return (extracted(a, b)) * n"), "{t}");
    // Statements that assign an outer variable cannot move.
    let start = pos(r, "\ttotal += x", 0, 0);
    let end = pos(r, "\treturn total", 0, 0);
    let a = actions(&mut s, "main.ls", Range::new(start, end));
    assert!(
        !titles(&a)
            .iter()
            .any(|t| t.starts_with("Extract into function")),
        "{:?}",
        titles(&a)
    );

    // Counting `for` loops to intervals.
    let a = actions(&mut s, "main.ls", at(r, "i = 0"));
    let t = run(&s, "main.ls", &a, "Convert to `for (integer i in", r);
    assert!(
        t.contains("for (integer i in [0..10[) {\n\tsum += i"),
        "{t}"
    );
    let a = actions(&mut s, "main.ls", at(r, "j = 1"));
    let t = run(&s, "main.ls", &a, "Convert to `for (integer j in", r);
    assert!(t.contains("for (integer j in [1..sum]) {"), "{t}");

    // An if / else if chain on one value to a switch.
    let a = actions(&mut s, "main.ls", at(r, "if (k"));
    let t = run(&s, "main.ls", &a, "Convert to `switch (k)`", r);
    assert!(
        t.ends_with(
            "switch (k) {\n\tcase 1:\n\t\tdebug(\"one\")\n\t\tbreak\n\tcase 2:\n\tcase 3:\n\t\tdebug(\"few\")\n\t\tbreak\n\tdefault:\n\t\tdebug(\"many\")\n}\n"
        ),
        "{t}"
    );
    s.shutdown();
}
