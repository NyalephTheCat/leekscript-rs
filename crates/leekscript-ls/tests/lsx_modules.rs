//! lsx modules in the editor: completion sees a file's own names and its imports (not the
//! bundle's), offers the other modules' exports with their import, completes import lists
//! and module paths; unknown names get an import quick fix, unused imports a hint.

mod common;

use common::{Session, apply, doc, pos};
use lsp_types::request as req;
use lsp_types::*;
use serde_json::json;

const MAIN: &str = r#"import { Cell } from "geo/cell"
import { total } from "geo/sum"

var c = new Cell(12)
var n = total([c.x, c.id])
debug(n)
"#;

const CELL: &str = r#"export @value class Cell {
	integer id
	get x() { return id % 10 }
}

export function cellAt(integer x, integer y) -> Cell { return new Cell(y * 10 + x) }
function helper() { return 1 }
"#;

const SUM: &str = r#"export @define global SIZE = 16

export function total(Array<integer> xs) {
	var t = 0
	for (var x in xs) t += x
	return t
}
"#;

fn files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("proj/.git/HEAD", "ref: refs/heads/main\n"),
        ("proj/main.lsx", MAIN),
        ("proj/geo/cell.lsx", CELL),
        ("proj/geo/sum.lsx", SUM),
    ]
}

fn start(name: &str) -> Session {
    let s = Session::start_closed(name, &files(), json!({}));
    s.open("proj/main.lsx");
    s.open("proj/geo/cell.lsx");
    s.open("proj/geo/sum.lsx");
    s
}

fn complete(s: &mut Session, rel: &str, p: Position) -> Vec<CompletionItem> {
    let r = s.request::<req::Completion>(CompletionParams {
        text_document_position: common::tdp(&s.uri(rel), p),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
        context: None,
    });
    serde_json::from_value(r).unwrap_or_default()
}

#[test]
fn completion_follows_the_modules() {
    let mut s = start("lsxmod-complete");
    // (analysed before the edits: completion then uses this program where they do not parse)
    assert!(s.diagnostics("proj/main.lsx").is_empty());
    // At the end of main: its names and imports, not the other modules' private names nor
    // the bundle's.
    let text = format!("{MAIN}var z = ");
    s.change("proj/main.lsx", &text);
    let end = Position::new(6, 8);
    let items = complete(&mut s, "proj/main.lsx", end);
    let find = |l: &str| items.iter().find(|i| i.label == l);
    assert!(find("Cell").is_some() && find("total").is_some());
    assert!(find("helper").is_none(), "a module's private function");
    let t = find("total").unwrap();
    assert!(t.detail.as_deref().unwrap_or("").contains("xs"), "{t:?}");
    // Another module's export: imported on acceptance, into the import of its module.
    let at = find("cellAt").expect("cellAt");
    assert_eq!(at.detail.as_deref(), Some("import from \"geo/cell\""));
    let edits = at.additional_text_edits.clone().unwrap();
    assert!(
        apply(&text, &edits).starts_with("import { Cell, cellAt } from \"geo/cell\"\n"),
        "{edits:?}"
    );
    // A define of a module not imported from: a new import after the last one.
    let size = find("SIZE").expect("SIZE");
    let edits = size.additional_text_edits.clone().unwrap();
    assert!(
        apply(&text, &edits).contains("import { total, SIZE } from \"geo/sum\"\n"),
        "{edits:?}"
    );
    assert!(
        find("match").is_some() && find("import").is_some(),
        "lsx keywords"
    );
    // Members: a property is read like a field.
    let text = format!("{MAIN}var z = c.");
    s.change("proj/main.lsx", &text);
    let items = complete(&mut s, "proj/main.lsx", Position::new(6, 10));
    let x = items.iter().find(|i| i.label == "x").expect("property x");
    assert_eq!(x.kind, Some(CompletionItemKind::PROPERTY));
    assert!(items.iter().all(|i| !i.label.starts_with("get_")));
    // An import list: what the module exports and the list does not hold.
    let text = MAIN.replace("import { Cell }", "import { Cell,  }");
    s.change("proj/main.lsx", &text);
    let items = complete(&mut s, "proj/main.lsx", Position::new(0, 15));
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(labels, vec!["cellAt"]);
    // A module path, without its extension.
    let text = format!("import {{ SIZE }} from \"geo/\"\n{MAIN}");
    s.change("proj/main.lsx", &text);
    let items = complete(&mut s, "proj/main.lsx", Position::new(0, 26));
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert!(
        labels.contains(&"cell") && labels.contains(&"sum"),
        "{labels:?}"
    );
    s.shutdown();
}

#[test]
fn imports_are_fixed_and_checked() {
    let mut s = start("lsxmod-fix");
    // A name another module exports, not imported: an error with a quick fix importing it.
    let text = format!("{MAIN}debug(cellAt(1, 2))\n");
    s.change("proj/main.lsx", &text);
    let d = s.diagnostics("proj/main.lsx");
    let unknown: Vec<&Diagnostic> = d
        .iter()
        .filter(|d| d.code == Some(NumberOrString::String("NOT_IMPORTED".into())))
        .collect();
    assert_eq!(unknown.len(), 1, "{d:?}");
    let r = s.request::<req::CodeActionRequest>(CodeActionParams {
        text_document: doc(&s.uri("proj/main.lsx")),
        range: unknown[0].range,
        context: CodeActionContext {
            diagnostics: vec![unknown[0].clone()],
            only: None,
            trigger_kind: None,
        },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let actions: Vec<CodeAction> = serde_json::from_value(r.clone()).unwrap_or_default();
    let fix = actions
        .iter()
        .find(|a| a.title.contains("Import `cellAt`"))
        .unwrap_or_else(|| panic!("{r}"));
    let edits = &fix.edit.as_ref().unwrap().changes.as_ref().unwrap()[&s.uri("proj/main.lsx")];
    assert!(apply(&text, edits).starts_with("import { Cell, cellAt } from \"geo/cell\"\n"));
    // An import nothing uses: a hint.
    let text = MAIN.replace("import { total }", "import { total, SIZE }");
    s.change("proj/main.lsx", &text);
    let d = s.diagnostics("proj/main.lsx");
    let unused: Vec<&Diagnostic> = d
        .iter()
        .filter(|d| d.code == Some(NumberOrString::String("UNUSED_IMPORT".into())))
        .collect();
    assert_eq!(unused.len(), 1, "{d:?}");
    assert_eq!(unused[0].range.start, pos(&text, "SIZE", 0, 0));
    s.shutdown();
}

#[test]
#[allow(clippy::mutable_key_type)]
fn module_paths_are_links_and_follow_renames() {
    let mut s = start("lsxmod-paths");
    // Links: the module paths of the imports.
    let r = s.request::<req::DocumentLinkRequest>(DocumentLinkParams {
        text_document: doc(&s.uri("proj/main.lsx")),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let links: Vec<DocumentLink> = serde_json::from_value(r).unwrap();
    let targets: Vec<String> = links
        .iter()
        .map(|l| {
            l.target
                .as_ref()
                .unwrap()
                .as_str()
                .rsplit("/proj/")
                .next()
                .unwrap()
                .into()
        })
        .collect();
    assert_eq!(targets, vec!["geo/cell.lsx", "geo/sum.lsx"]);
    assert_eq!(links[0].range.start, pos(MAIN, "geo/cell", 0, 0));
    // Moving a module rewrites the paths that import it, without the extension.
    let r = s.request::<req::WillRenameFiles>(RenameFilesParams {
        files: vec![FileRename {
            old_uri: s.uri("proj/geo/cell.lsx").as_str().into(),
            new_uri: s.uri("proj/map/cell.lsx").as_str().into(),
        }],
    });
    let edit: WorkspaceEdit = serde_json::from_value(r.clone()).unwrap_or_else(|_| panic!("{r}"));
    let changes = edit.changes.unwrap();
    let main = &changes[&s.uri("proj/main.lsx")];
    assert!(
        apply(MAIN, main).starts_with("import { Cell } from \"map/cell\"\n"),
        "{main:?}"
    );
    s.shutdown();
}
