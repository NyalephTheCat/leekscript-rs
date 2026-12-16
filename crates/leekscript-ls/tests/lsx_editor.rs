//! lsx in the editor: navigation through what the passes rewrite or compute away (value
//! classes, properties, `@inline` functions, `unroll` loops, `@define` constants, imports),
//! across modules, and renames that only touch names written in the sources.

mod common;

use std::collections::HashMap;

use common::{Session, apply, pos, tdp};
use lsp_types::request as req;
use lsp_types::*;
use serde_json::{Value, json};

const MAIN: &str = r#"import { Cell, cellAt, near } from "geo/cell"
import { SIZE, total } from "geo/sum"

Cell c = cellAt(2, 3)
var d = near(c, 1)
var s = 0
for (var i in unroll(SIZE)) s += c.x * i
debug([d, s, total([c.id, SIZE])])
"#;

const CELL: &str = r#"// Cells of a grid.

export @value class Cell {
	integer id
	get x() { return id % 10 }
	get y() { return id \ 10 }
	integer distance(Cell o) {
		var dx = x - o.x
		var dy = y - o.y
		return (dx < 0 ? -dx : dx) + (dy < 0 ? -dy : dy)
	}
}

export function cellAt(integer x, integer y) -> Cell { return new Cell(y * 10 + x) }

export @inline function near(Cell c, integer r) {
	var far = c.x + r
	return far < 10
}
"#;

const SUM: &str = r#"export @define global SIZE = 0x1_0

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

/// (file name, line, character) of locations.
fn locs(v: &Value) -> Vec<(String, u32, u32)> {
    let l: Vec<Location> = serde_json::from_value(v.clone()).unwrap_or_default();
    let mut out: Vec<(String, u32, u32)> = l
        .into_iter()
        .map(|l| {
            (
                l.uri.as_str().rsplit('/').next().unwrap().to_string(),
                l.range.start.line,
                l.range.start.character,
            )
        })
        .collect();
    out.sort();
    out
}

fn definition(s: &mut Session, rel: &str, p: Position) -> Vec<(String, u32, u32)> {
    let r = s.request::<req::GotoDefinition>(GotoDefinitionParams {
        text_document_position_params: tdp(&s.uri(rel), p),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    locs(&r)
}

fn references(s: &mut Session, rel: &str, p: Position) -> Vec<(String, u32, u32)> {
    let r = s.request::<req::References>(ReferenceParams {
        text_document_position: tdp(&s.uri(rel), p),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
        context: ReferenceContext {
            include_declaration: true,
        },
    });
    locs(&r)
}

/// The texts of the files after a rename at a position.
#[allow(clippy::mutable_key_type)]
fn rename(s: &mut Session, rel: &str, p: Position, to: &str) -> HashMap<String, String> {
    let r = s.request::<req::Rename>(RenameParams {
        text_document_position: tdp(&s.uri(rel), p),
        new_name: to.into(),
        work_done_progress_params: Default::default(),
    });
    let edit: WorkspaceEdit = serde_json::from_value(r.clone()).unwrap_or_else(|_| panic!("{r}"));
    let mut out = HashMap::new();
    for (uri, edits) in edit.changes.unwrap_or_default() {
        let name = uri.as_str().rsplit("/proj/").next().unwrap().to_string();
        let text = files()
            .into_iter()
            .find(|(f, _)| f.ends_with(&name))
            .unwrap()
            .1;
        out.insert(name, apply(text, &edits));
    }
    out
}

#[test]
fn hover_reaches_what_the_passes_rewrite() {
    let mut s = start("lsxed-hover");
    // A value class's field and property, inside its methods and from another module.
    let h = s.hover("proj/geo/cell.lsx", pos(CELL, "id % 10", 0, 0));
    assert!(h.contains("Cell.id: integer"), "{h}");
    let h = s.hover("proj/geo/cell.lsx", pos(CELL, "x - o.x", 0, 0));
    assert!(
        h.contains("Cell.x()") && h.contains("property getter"),
        "{h}"
    );
    let h = s.hover("proj/main.lsx", pos(MAIN, "c.x", 0, 2));
    assert!(h.contains("Cell.x()"), "{h}");
    // An `@inline` function's local (the function is not expanded for the editor).
    let h = s.hover("proj/geo/cell.lsx", pos(CELL, "far <", 0, 0));
    assert!(h.contains("var far"), "{h}");
    // An `unroll` loop's variable.
    let h = s.hover("proj/main.lsx", pos(MAIN, "* i", 0, 2));
    assert!(h.contains("var i: integer"), "{h}");
    // A `@define` constant: its value, at its declaration, a read and an import.
    let h = s.hover("proj/main.lsx", pos(MAIN, "SIZE))", 0, 0));
    assert!(
        h.contains("@define global SIZE = 0x1_0") && h.contains("= 16"),
        "{h}"
    );
    let h = s.hover("proj/main.lsx", pos(MAIN, "SIZE,", 0, 0));
    assert!(h.contains("@define global SIZE"), "{h}");
    // An imported name, in the import.
    let h = s.hover("proj/main.lsx", pos(MAIN, "cellAt,", 0, 0));
    assert!(h.contains("function cellAt(x: integer, y: integer)"), "{h}");
    // No diagnostic: no false warning from the generated code (the value's parameter, an
    // inlined body's locals).
    for f in ["proj/main.lsx", "proj/geo/cell.lsx", "proj/geo/sum.lsx"] {
        let d = s.diagnostics(f);
        assert!(d.is_empty(), "{f}: {d:?}");
    }
    s.shutdown();
}

#[test]
fn navigation_across_modules() {
    let mut s = start("lsxed-nav");
    let cell = "cell.lsx".to_string();
    let main = "main.lsx".to_string();
    // Definition: an import's name, an imported function, a property, a define.
    assert_eq!(
        definition(&mut s, "proj/main.lsx", pos(MAIN, "cellAt,", 0, 0)),
        vec![(cell.clone(), 13, 16)]
    );
    assert_eq!(
        definition(&mut s, "proj/main.lsx", pos(MAIN, "near(c", 0, 0)),
        vec![(cell.clone(), 15, 24)]
    );
    assert_eq!(
        definition(&mut s, "proj/main.lsx", pos(MAIN, "c.x", 0, 2)),
        vec![(cell.clone(), 4, 5)]
    );
    assert_eq!(
        definition(&mut s, "proj/main.lsx", pos(MAIN, "SIZE))", 0, 0)),
        vec![("sum.lsx".to_string(), 0, 22)]
    );
    // References: of a function (declaration, import, call), of a define.
    assert_eq!(
        references(&mut s, "proj/geo/cell.lsx", pos(CELL, "cellAt", 0, 0)),
        vec![
            (cell.clone(), 13, 16),
            (main.clone(), 0, 15),
            (main.clone(), 3, 9)
        ]
    );
    let r = references(&mut s, "proj/geo/sum.lsx", pos(SUM, "SIZE", 0, 0));
    assert_eq!(r.len(), 4, "{r:?}");
    // A property: its declaration and its reads, inside the class and outside.
    let r = references(&mut s, "proj/geo/cell.lsx", pos(CELL, "x()", 0, 0));
    assert!(
        r.contains(&(cell.clone(), 4, 5))
            && r.contains(&(cell.clone(), 7, 11))
            && r.contains(&(cell.clone(), 7, 17))
            && r.contains(&(main.clone(), 6, 35)),
        "{r:?}"
    );
    // Call hierarchy: `total`, called by the main block; highlights of a property.
    let r = s.request::<req::CallHierarchyPrepare>(CallHierarchyPrepareParams {
        text_document_position_params: tdp(&s.uri("proj/geo/sum.lsx"), pos(SUM, "total", 0, 0)),
        work_done_progress_params: Default::default(),
    });
    let items: Vec<CallHierarchyItem> = serde_json::from_value(r).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "total");
    let r = s.request::<req::CallHierarchyIncomingCalls>(CallHierarchyIncomingCallsParams {
        item: items[0].clone(),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let calls: Vec<CallHierarchyIncomingCall> = serde_json::from_value(r).unwrap();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].from.uri.as_str().ends_with("main.lsx"));
    let r = s.request::<req::DocumentHighlightRequest>(DocumentHighlightParams {
        text_document_position_params: tdp(&s.uri("proj/geo/cell.lsx"), pos(CELL, "x - o.x", 0, 0)),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let h: Vec<DocumentHighlight> = serde_json::from_value(r).unwrap();
    let mut lines: Vec<(u32, u32)> = h
        .iter()
        .map(|h| (h.range.start.line, h.range.start.character))
        .collect();
    lines.sort();
    assert_eq!(lines, vec![(4, 5), (7, 11), (7, 17), (16, 13)], "{h:?}");
    s.shutdown();
}

#[test]
fn renames_touch_source_names_only() {
    let mut s = start("lsxed-rename");
    // An exported function: its declaration, the import, the call.
    let out = rename(
        &mut s,
        "proj/main.lsx",
        pos(MAIN, "cellAt(2", 0, 0),
        "cellOf",
    );
    assert_eq!(out.len(), 2, "{out:?}");
    assert!(
        out["main.lsx"].contains("import { Cell, cellOf, near }")
            && out["main.lsx"].contains("Cell c = cellOf(2, 3)"),
        "{}",
        out["main.lsx"]
    );
    assert!(
        out["geo/cell.lsx"].contains("export function cellOf("),
        "{}",
        out["geo/cell.lsx"]
    );
    // A define, from a read.
    let out = rename(&mut s, "proj/main.lsx", pos(MAIN, "SIZE))", 0, 0), "COUNT");
    assert!(
        out["main.lsx"].contains("import { COUNT, total }")
            && out["main.lsx"].contains("unroll(COUNT)")
            && out["main.lsx"].contains("COUNT])"),
        "{}",
        out["main.lsx"]
    );
    assert!(
        out["geo/sum.lsx"].contains("@define global COUNT = 0x1_0"),
        "{}",
        out["geo/sum.lsx"]
    );
    // A value class's field, read bare in its methods and through values.
    let out = rename(&mut s, "proj/geo/cell.lsx", pos(CELL, "id\n", 0, 0), "key");
    assert!(
        out["geo/cell.lsx"].contains("integer key\n")
            && out["geo/cell.lsx"].contains("return key % 10"),
        "{}",
        out["geo/cell.lsx"]
    );
    assert!(
        out["main.lsx"].contains("c.key, SIZE"),
        "{}",
        out["main.lsx"]
    );
    // A property, from a read: its getter and every read.
    let out = rename(&mut s, "proj/main.lsx", pos(MAIN, "x * i", 0, 0), "col");
    assert!(
        out["geo/cell.lsx"].contains("get col()")
            && out["geo/cell.lsx"].contains("var dx = col - o.col")
            && out["geo/cell.lsx"].contains("var far = c.col + r"),
        "{}",
        out["geo/cell.lsx"]
    );
    assert!(
        out["main.lsx"].contains("s += c.col * i"),
        "{}",
        out["main.lsx"]
    );
    // Signature help of an imported function.
    let r = s.request::<req::SignatureHelpRequest>(SignatureHelpParams {
        context: None,
        text_document_position_params: tdp(&s.uri("proj/main.lsx"), pos(MAIN, "2, 3)", 0, 0)),
        work_done_progress_params: Default::default(),
    });
    assert!(
        r.to_string().contains("cellAt(x: integer, y: integer)"),
        "{r}"
    );
    s.shutdown();
}

#[test]
fn symbols_and_hints_show_the_sources() {
    let mut s = start("lsxed-symbols");
    // Document symbols: the value class with its field and property, the inline function,
    // the define.
    let r = s.request::<req::DocumentSymbolRequest>(DocumentSymbolParams {
        text_document: common::doc(&s.uri("proj/geo/cell.lsx")),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let syms: Vec<DocumentSymbol> = serde_json::from_value(r).unwrap();
    let names: Vec<(&str, SymbolKind)> = syms.iter().map(|d| (d.name.as_str(), d.kind)).collect();
    assert_eq!(
        names,
        vec![
            ("Cell", SymbolKind::STRUCT),
            ("cellAt", SymbolKind::FUNCTION),
            ("near", SymbolKind::FUNCTION)
        ]
    );
    let members: Vec<(&str, SymbolKind)> = syms[0]
        .children
        .iter()
        .flatten()
        .map(|d| (d.name.as_str(), d.kind))
        .collect();
    assert_eq!(
        members,
        vec![
            ("id", SymbolKind::FIELD),
            ("x", SymbolKind::PROPERTY),
            ("y", SymbolKind::PROPERTY),
            ("distance", SymbolKind::METHOD)
        ]
    );
    assert!(
        syms[1]
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("cellAt(x: integer"),
        "{:?}",
        syms[1].detail
    );
    let r = s.request::<req::DocumentSymbolRequest>(DocumentSymbolParams {
        text_document: common::doc(&s.uri("proj/geo/sum.lsx")),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let syms: Vec<DocumentSymbol> = serde_json::from_value(r).unwrap();
    assert_eq!(syms[0].name, "SIZE");
    assert_eq!(syms[0].kind, SymbolKind::CONSTANT);
    assert_eq!(syms[0].detail.as_deref(), Some("@define 0x1_0"));
    // Workspace symbols: the names as written.
    let r = s.request::<req::WorkspaceSymbolRequest>(WorkspaceSymbolParams {
        query: "x".into(),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let found: Vec<SymbolInformation> = serde_json::from_value(r).unwrap();
    let names: Vec<&str> = found.iter().map(|w| w.name.as_str()).collect();
    assert!(names.contains(&"x"), "{names:?}");
    assert!(!names.iter().any(|n| n.contains("get_")), "{names:?}");
    // Inlay hints: types and parameter names of what is written, none for the code the
    // passes made (a setter's call, a getter's).
    let r = s.request::<req::InlayHintRequest>(InlayHintParams {
        text_document: common::doc(&s.uri("proj/main.lsx")),
        range: Range::new(Position::new(0, 0), Position::new(20, 0)),
        work_done_progress_params: Default::default(),
    });
    let hints: Vec<InlayHint> = serde_json::from_value(r).unwrap();
    let labels: Vec<(u32, u32, String)> = hints
        .iter()
        .map(|h| {
            let InlayHintLabel::String(l) = &h.label else {
                panic!()
            };
            (h.position.line, h.position.character, l.clone())
        })
        .collect();
    assert!(labels.contains(&(3, 16, "x:".into())), "{labels:?}");
    assert_eq!(
        labels,
        vec![
            (3, 16, "x:".into()),
            (3, 19, "y:".into()),
            (4, 16, "r:".into()),
            (5, 5, ": integer".into()),
            (6, 10, ": integer".into()),
            (7, 19, "xs:".into())
        ]
    );
    s.shutdown();
}

#[test]
fn hover_says_what_the_build_makes() {
    const UNIT: &str = r#"class Unit {
	@packed("pos", 10) integer cell
	@packed("pos", 6) integer mp
}
var u = new Unit()
u.mp = 3
debug(u.cell + u.mp)
"#;
    let mut files = files();
    files.push(("proj/unit.lsx", UNIT));
    let mut s = Session::start_closed("lsxed-notes", &files, json!({}));
    s.open("proj/main.lsx");
    s.open("proj/geo/cell.lsx");
    s.open("proj/unit.lsx");
    // A value class, at a use.
    let h = s.hover("proj/main.lsx", pos(MAIN, "Cell c", 0, 0));
    assert!(
        h.contains("no object at run time: a value is its field `integer id`"),
        "{h}"
    );
    // An `@inline` function, at a call.
    let h = s.hover("proj/main.lsx", pos(MAIN, "near(c", 0, 0));
    assert!(h.contains("`@inline`: its body is expanded"), "{h}");
    // Packed fields: their bits.
    let h = s.hover("proj/unit.lsx", pos(UNIT, "mp)", 0, 0));
    assert!(h.contains("bits 10–15 of `pos`"), "{h}");
    let h = s.hover("proj/unit.lsx", pos(UNIT, "cell\n", 0, 0));
    assert!(h.contains("bits 0–9 of `pos`"), "{h}");
    s.shutdown();
}
