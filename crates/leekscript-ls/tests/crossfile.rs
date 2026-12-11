//! Files analysed through the programs including them: a file opened on its own sees the
//! classes, functions and globals its program root declares in other files.

mod common;

use common::{Session, pos, tdp};
use lsp_types::request as req;
use lsp_types::*;
use serde_json::{Value, json};

/// The program root: it includes the core, then the search.
const MAIN: &str = "include(\"core/core.ls\")\ninclude(\"search/search.ls\")\ninclude(\"fun/fun.ls\")\nvar b = new Brain()\ndebug(b.pick(new World()))\n";
const CORE: &str = "include(\"item.ls\")\ninclude(\"world.ls\")\n";
const ITEM: &str = "/** A weapon or a chip. */\nclass Item {\n\tinteger cost = 1\n\tstring name = \"\"\n\tinteger price() { return this.cost * 2 }\n}\n";
const WORLD: &str = "class World {\n\tArray<Item> items = [new Item()]\n}\n";
/// brain.ls comes before node.ls: `Node` is declared later in the program.
const SEARCH: &str = "include(\"brain.ls\")\ninclude(\"node.ls\")\n";
const BRAIN: &str = "class Brain {\n\tItem? pick(World w) {\n\t\tItem? best = null\n\t\tfor (Item it in w.items) {\n\t\t\tif (best == null || it.cost < best.cost) { best = it }\n\t\t}\n\t\tNode? n = null\n\t\tvar first = new Item()\n\t\tdebug(Node.MAX)\n\t\treturn best\n\t}\n}\n";
const NODE: &str = "class Node {\n\tinteger depth = 0\n\tstatic final integer MAX = 3\n}\n";
const FUN: &str = "include(\"pipo.ls\")\n";
/// Included by main.ls (through fun.ls) and by preview.ls.
const PIPO: &str = "function pipo() { return 1 }\n";
const PREVIEW: &str = "include(\"fun/pipo.ls\")\ndebug(pipo())\n";
const ALONE: &str = "var a = 1\ndebug(a)\n";

fn files() -> Vec<(&'static str, &'static str)> {
    vec![
        // A repository inside the workspace folder: the project is the repository.
        ("proj/.git/HEAD", "ref: refs/heads/main\n"),
        ("proj/main.ls", MAIN),
        ("proj/core/core.ls", CORE),
        ("proj/core/item.ls", ITEM),
        ("proj/core/world.ls", WORLD),
        ("proj/search/search.ls", SEARCH),
        ("proj/search/brain.ls", BRAIN),
        ("proj/search/node.ls", NODE),
        ("proj/fun/fun.ls", FUN),
        ("proj/fun/pipo.ls", PIPO),
        ("proj/preview.ls", PREVIEW),
        ("proj/alone.ls", ALONE),
        // Another project of the workspace declaring an `Item` too.
        ("other/item.ls", "class Item {}\n"),
    ]
}

fn errors(s: &mut Session, rel: &str) -> Vec<String> {
    s.diagnostics(rel)
        .into_iter()
        .filter(|d| d.severity == Some(DiagnosticSeverity::ERROR))
        .map(|d| {
            format!(
                "{}:{} {}",
                d.range.start.line, d.range.start.character, d.message
            )
        })
        .collect()
}

fn names(v: &Value) -> Vec<String> {
    let l: Vec<Location> = serde_json::from_value(v.clone()).unwrap_or_default();
    let mut out: Vec<String> = l
        .into_iter()
        .map(|l| {
            let u = l.uri.as_str();
            u[u.find("/proj/").map_or(0, |i| i + 6)..].to_string()
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

#[test]
fn a_file_sees_its_program() {
    let mut s = Session::start_closed("crossfile", &files(), json!({ "version": 4 }));
    s.open("proj/search/brain.ls");
    let brain = s.uri("proj/search/brain.ls");
    // Item, World (core/) and Node (declared after brain.ls) are known: no parse error.
    assert_eq!(errors(&mut s, "proj/search/brain.ls"), Vec::<String>::new());

    // Hover and definition on `Item` lead to core/item.ls.
    let at = pos(BRAIN, "Item? best", 0, 1);
    let h = s.hover("proj/search/brain.ls", at);
    assert!(
        h.contains("class Item") && h.contains("A weapon or a chip"),
        "{h}"
    );
    let d = s.request::<req::GotoDefinition>(GotoDefinitionParams {
        text_document_position_params: tdp(&brain, at),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    assert_eq!(names(&d), vec!["core/item.ls"]);
    // `Node`, declared in a file included after this one.
    let d = s.request::<req::GotoDefinition>(GotoDefinitionParams {
        text_document_position_params: tdp(&brain, pos(BRAIN, "Node?", 0, 1)),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    assert_eq!(names(&d), vec!["search/node.ls"]);

    // References over the program (not the other project's Item).
    let r = s.request::<req::References>(ReferenceParams {
        text_document_position: tdp(&brain, at),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
        context: ReferenceContext {
            include_declaration: true,
        },
    });
    assert_eq!(
        names(&r),
        vec!["core/item.ls", "core/world.ls", "search/brain.ls"]
    );

    // Rename from brain.ls edits every file of the program using the class.
    let e = s.request::<req::Rename>(RenameParams {
        text_document_position: tdp(&brain, at),
        new_name: "Thing".into(),
        work_done_progress_params: Default::default(),
    });
    let mut files: Vec<String> = e["changes"]
        .as_object()
        .expect("changes")
        .keys()
        .map(|u| u[u.find("/proj/").unwrap() + 6..].to_string())
        .collect();
    files.sort();
    assert_eq!(
        files,
        vec!["core/item.ls", "core/world.ls", "search/brain.ls"]
    );

    // Members of a class of another file: completion after `it.`.
    let c = s.request::<req::Completion>(CompletionParams {
        text_document_position: tdp(&brain, pos(BRAIN, "it.cost", 0, 3)),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
        context: None,
    });
    let labels: Vec<&str> = c
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|i| i["label"].as_str())
        .collect();
    assert!(
        labels.contains(&"cost") && labels.contains(&"price"),
        "{labels:?}"
    );

    // Inlay hint: the class of `var first = new Item()`.
    let hints = s.request::<req::InlayHintRequest>(InlayHintParams {
        text_document: TextDocumentIdentifier { uri: brain.clone() },
        range: Range::new(Position::new(0, 0), Position::new(20, 0)),
        work_done_progress_params: Default::default(),
    });
    assert!(hints.to_string().contains("Item"), "{hints}");

    // Semantic tokens: `Item` is a class (type index 2) in brain.ls.
    let t = s.request::<req::SemanticTokensFullRequest>(SemanticTokensParams {
        text_document: TextDocumentIdentifier { uri: brain.clone() },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let data: Vec<u32> = serde_json::from_value(t["data"].clone()).unwrap();
    assert!(data.chunks(5).any(|c| c[3] == 2), "{data:?}");
    // `Node.MAX`, a static final field of another file: a static read-only property.
    let max = pos(BRAIN, "MAX", 0, 0);
    let (mut line, mut col) = (0, 0);
    let mut found = None;
    for c in data.chunks(5) {
        if c[0] > 0 {
            col = 0;
        }
        line += c[0];
        col += c[1];
        if line == max.line && col == max.character {
            found = Some((c[3], c[4]));
        }
    }
    assert_eq!(found, Some((5, (1 << 1) | (1 << 2))), "{data:?}");

    // The program of brain.ls: main.ls.
    let info = s.raw_request("leekscript/programInfo", json!({ "uri": brain }));
    assert!(
        info["active"].as_str().unwrap().ends_with("/proj/main.ls"),
        "{info}"
    );
    assert!(
        info["project"].as_str().unwrap().ends_with("/proj"),
        "{info}"
    );
    assert_eq!(info["standalone"], false);
    assert!(
        info["includedBy"][0]
            .as_str()
            .unwrap()
            .ends_with("search/search.ls")
    );
    s.shutdown();
}

#[test]
fn edits_in_other_files_reach_the_program() {
    let mut s = Session::start_closed("crossfile-edits", &files(), json!({ "version": 4 }));
    // brain.ls uses a class nobody declares yet.
    let text = BRAIN.replace("Node? n = null", "Gem? g = null");
    s.open("proj/search/brain.ls");
    s.change("proj/search/brain.ls", &text);
    assert!(!errors(&mut s, "proj/search/brain.ls").is_empty());
    // An unsaved edit of core/item.ls declares it: brain.ls is analysed again.
    s.open("proj/core/item.ls");
    s.change("proj/core/item.ls", &format!("{ITEM}class Gem {{}}\n"));
    assert_eq!(errors(&mut s, "proj/search/brain.ls"), Vec::<String>::new());
    // And removing it brings the errors back.
    s.change("proj/core/item.ls", ITEM);
    assert!(!errors(&mut s, "proj/search/brain.ls").is_empty());
    s.shutdown();
}

#[test]
fn several_roots_standalone_files_and_pins() {
    let mut s = Session::start_closed("crossfile-roots", &files(), json!({ "version": 4 }));
    s.open("proj/fun/pipo.ls");
    let pipo = s.uri("proj/fun/pipo.ls");
    let info = s.raw_request("leekscript/programInfo", json!({ "uri": pipo }));
    let roots: Vec<&str> = info["roots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["uri"].as_str().unwrap())
        .collect();
    // main.ls (9 files) before preview.ls (2).
    assert_eq!(roots.len(), 2, "{info}");
    assert!(roots[0].ends_with("/proj/main.ls") && roots[1].ends_with("/proj/preview.ls"));
    assert_eq!(info["roots"][0]["files"], 9);
    assert!(info["active"].as_str().unwrap().ends_with("/proj/main.ls"));
    // Choosing preview.ls.
    let preview = s.uri("proj/preview.ls");
    let r = s.request::<req::ExecuteCommand>(ExecuteCommandParams {
        command: "leekscript.server.setProgramRoot".into(),
        arguments: vec![json!(pipo), json!(preview)],
        work_done_progress_params: Default::default(),
    });
    assert_eq!(r, Value::Null);
    let info = s.raw_request("leekscript/programInfo", json!({ "uri": pipo }));
    assert!(
        info["active"]
            .as_str()
            .unwrap()
            .ends_with("/proj/preview.ls"),
        "{info}"
    );
    assert!(
        info["pinned"]
            .as_str()
            .unwrap()
            .ends_with("/proj/preview.ls")
    );
    // Back to automatic.
    s.request::<req::ExecuteCommand>(ExecuteCommandParams {
        command: "leekscript.server.setProgramRoot".into(),
        arguments: vec![json!(pipo), Value::Null],
        work_done_progress_params: Default::default(),
    });
    let info = s.raw_request("leekscript/programInfo", json!({ "uri": pipo }));
    assert!(
        info["active"].as_str().unwrap().ends_with("/proj/main.ls"),
        "{info}"
    );

    // A file nothing includes is its own program; once main.ls includes it, it is part of
    // main's.
    s.open("proj/alone.ls");
    let alone = s.uri("proj/alone.ls");
    let info = s.raw_request("leekscript/programInfo", json!({ "uri": alone }));
    assert_eq!(info["standalone"], true, "{info}");
    assert!(info["active"].as_str().unwrap().ends_with("/proj/alone.ls"));
    s.open("proj/main.ls");
    s.change("proj/main.ls", &format!("include(\"alone.ls\")\n{MAIN}"));
    s.diagnostics("proj/main.ls");
    let info = s.raw_request("leekscript/programInfo", json!({ "uri": alone }));
    assert_eq!(info["standalone"], false, "{info}");
    assert!(
        info["active"].as_str().unwrap().ends_with("/proj/main.ls"),
        "{info}"
    );
    s.shutdown();
}
