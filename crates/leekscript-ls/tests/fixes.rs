//! Quick fixes through the program: close names, missing members created in the class's
//! file, element types of bare containers, include path completion.

mod common;

use common::{Session, apply, pos};
use lsp_types::request as req;
use lsp_types::*;
use serde_json::{Value, json};

const MAIN: &str = "include(\"core/item.ls\")\ninclude(\"use.ls\")\n";
const ITEM: &str =
    "class Item {\n\tinteger cost = 1\n\tinteger price() { return this.cost * 2 }\n}\n";
const USE: &str = "function compute(Item it) {\n\treturn it.cots\n}\nfunction other(Item it, integer w) {\n\tit.weigh(3, w)\n\tit.label = \"a\"\n\treturn Item.make()\n}\nArray cells = [1, 2]\ndebug(compte(new Item()))\ndebug(other(new Item(), 1))\ndebug(cells)\n";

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

/// The edits of the action titled `title` to the file `rel`, applied to `text`.
fn run(s: &Session, list: &[Value], title: &str, rel: &str, text: &str) -> String {
    let a = list
        .iter()
        .find(|a| a["title"].as_str().unwrap() == title)
        .unwrap_or_else(|| {
            let titles: Vec<&str> = list.iter().map(|a| a["title"].as_str().unwrap()).collect();
            panic!("no `{title}` in {titles:?}")
        });
    let edits: Vec<TextEdit> =
        serde_json::from_value(a["edit"]["changes"][s.uri(rel).as_str()].clone())
            .unwrap_or_else(|_| panic!("no edit of {rel} in {a}"));
    apply(text, &edits)
}

fn at(text: &str, needle: &str, delta: u32) -> Range {
    let p = pos(text, needle, 0, delta);
    Range::new(p, p)
}

#[test]
fn fixes_through_the_program() {
    let mut s = Session::start_closed(
        "fixes",
        &[("main.ls", MAIN), ("core/item.ls", ITEM), ("use.ls", USE)],
        json!({ "version": 4 }),
    );
    s.open("use.ls");

    // A typo'd member of a class declared in another file.
    let list = actions(&mut s, "use.ls", at(USE, "cots", 1));
    let fixed = run(&s, &list, "Change `cots` to `cost`", "use.ls", USE);
    assert!(fixed.contains("return it.cost\n"), "{fixed}");
    // Or create it, in core/item.ls.
    let created = run(
        &s,
        &list,
        "Create field `cots` in class `Item`",
        "core/item.ls",
        ITEM,
    );
    assert_eq!(
        created,
        "class Item {\n\tinteger cost = 1\n\tinteger price() { return this.cost * 2 }\n\tcots\n}\n"
    );

    // A missing method, its parameters named after the arguments.
    let list = actions(&mut s, "use.ls", at(USE, "weigh", 1));
    let created = run(
        &s,
        &list,
        "Create method `weigh` in class `Item`",
        "core/item.ls",
        ITEM,
    );
    assert!(
        created.contains("\tweigh(arg1, w) {\n\t\t// TODO\n\t}\n}\n"),
        "{created}"
    );
    // A missing field assigned a string: typed.
    let list = actions(&mut s, "use.ls", at(USE, "label", 1));
    let created = run(
        &s,
        &list,
        "Create field `label` in class `Item`",
        "core/item.ls",
        ITEM,
    );
    assert!(created.contains("\tstring label\n}\n"), "{created}");
    // A missing static method.
    let list = actions(&mut s, "use.ls", at(USE, "make", 1));
    let created = run(
        &s,
        &list,
        "Create static method `make` in class `Item`",
        "core/item.ls",
        ITEM,
    );
    assert!(created.contains("\tstatic make() {\n"), "{created}");

    // A typo'd function name.
    let list = actions(&mut s, "use.ls", at(USE, "compte", 1));
    let fixed = run(&s, &list, "Change `compte` to `compute`", "use.ls", USE);
    assert!(fixed.contains("debug(compute(new Item()))"), "{fixed}");

    // The element types of a bare Array.
    let list = actions(&mut s, "use.ls", at(USE, "Array cells", 1));
    let fixed = run(
        &s,
        &list,
        "Declare the element types `Array<integer>`",
        "use.ls",
        USE,
    );
    assert!(fixed.contains("Array<integer> cells = [1, 2]"), "{fixed}");
    s.shutdown();
}

#[test]
fn include_path_completion() {
    let text = "include(\"core/\")\ninclude(\"\")\n// a/b\n";
    let mut s = Session::start_closed(
        "include-completion",
        &[("main.ls", text), ("core/item.ls", ITEM), ("use.ls", USE)],
        json!({ "version": 4 }),
    );
    s.open("main.ls");
    let uri = s.uri("main.ls");
    let complete = |s: &mut Session, p: Position, trigger: Option<&str>| -> Vec<String> {
        let r = s.request::<req::Completion>(CompletionParams {
            text_document_position: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position: p,
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
            context: trigger.map(|t| CompletionContext {
                trigger_kind: CompletionTriggerKind::TRIGGER_CHARACTER,
                trigger_character: Some(t.into()),
            }),
        });
        let mut v: Vec<String> = r
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["label"].as_str().unwrap().to_string())
            .collect();
        v.sort();
        v
    };
    assert_eq!(
        complete(&mut s, pos(text, "core/", 0, 5), Some("/")),
        vec!["item.ls"]
    );
    assert_eq!(
        complete(&mut s, pos(text, "\"\"", 0, 1), Some("\"")),
        vec!["core/", "use.ls"]
    );
    // `/` in a comment completes nothing.
    assert!(complete(&mut s, pos(text, "a/b", 0, 2), Some("/")).is_empty());
    s.shutdown();
}
