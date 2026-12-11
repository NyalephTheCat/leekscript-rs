//! Editing extras: type hierarchy, include paths on file renames, linked editing, range
//! formatting.

mod common;

use common::{Session, apply, pos, tdp};
use lsp_types::request as req;
use lsp_types::*;
use serde_json::json;

const MAIN: &str = "include(\"lib/shapes.ls\")\ninclude(\"/util\")\nvar sq = new Square()\nfunction f(count) {\n\tvar total = count + 1\n\treturn total * count\n}\ndebug(sq.area() + f(2) + u())\n";
const SHAPES: &str = "include(\"../util.ls\")\nclass Shape {\n\tarea() { return 0 }\n}\nclass Square extends Shape {}\nclass Circle extends Shape {}\n";
const UTIL: &str = "function u() { return 1 }\n";

#[test]
fn type_hierarchy() {
    let mut s = Session::start(
        "edit-types",
        &[
            ("main.ls", MAIN),
            ("lib/shapes.ls", SHAPES),
            ("util.ls", UTIL),
        ],
        json!({ "version": 4 }),
    );
    let r = s.request::<req::TypeHierarchyPrepare>(TypeHierarchyPrepareParams {
        text_document_position_params: tdp(&s.uri("main.ls"), pos(MAIN, "sq.area", 0, 0)),
        work_done_progress_params: Default::default(),
    });
    let items: Vec<TypeHierarchyItem> = serde_json::from_value(r).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "Square");
    assert_eq!(items[0].detail.as_deref(), Some("extends Shape"));
    let r = s.request::<req::TypeHierarchySupertypes>(TypeHierarchySupertypesParams {
        item: items[0].clone(),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let sup: Vec<TypeHierarchyItem> = serde_json::from_value(r).unwrap();
    assert_eq!(
        sup.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
        ["Shape"]
    );
    let r = s.request::<req::TypeHierarchySubtypes>(TypeHierarchySubtypesParams {
        item: sup[0].clone(),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let sub: Vec<TypeHierarchyItem> = serde_json::from_value(r).unwrap();
    let mut names: Vec<&str> = sub.iter().map(|i| i.name.as_str()).collect();
    names.sort();
    assert_eq!(names, ["Circle", "Square"]);
    s.shutdown();
}

#[test]
fn renames_update_includes() {
    let mut s = Session::start(
        "edit-rename",
        &[
            ("main.ls", MAIN),
            ("lib/shapes.ls", SHAPES),
            ("util.ls", UTIL),
        ],
        json!({ "version": 4 }),
    );
    let rename = |s: &mut Session, from: &str, to: &str| -> serde_json::Value {
        let old = s.uri(from).as_str().to_string();
        let new = old.replace(from, to);
        s.request::<req::WillRenameFiles>(RenameFilesParams {
            files: vec![FileRename {
                old_uri: old,
                new_uri: new,
            }],
        })
    };
    let edits = |s: &Session, r: &serde_json::Value, rel: &str| -> Vec<TextEdit> {
        serde_json::from_value(r["changes"][s.uri(rel).as_str()].clone()).unwrap_or_default()
    };
    // util.ls moves into lib/: both includes follow, each in its own style.
    let r = rename(&mut s, "util.ls", "lib/util.ls");
    assert_eq!(
        apply(MAIN, &edits(&s, &r, "main.ls")),
        MAIN.replace("include(\"/util\")", "include(\"/lib/util\")")
    );
    assert_eq!(
        apply(SHAPES, &edits(&s, &r, "lib/shapes.ls")),
        SHAPES.replace("../util.ls", "util.ls")
    );
    // The lib folder is renamed: main's include changes, and shapes' own relative include
    // still works (no edit).
    let r = rename(&mut s, "lib", "geometry");
    assert_eq!(
        apply(MAIN, &edits(&s, &r, "main.ls")),
        MAIN.replace("lib/shapes.ls", "geometry/shapes.ls")
    );
    assert!(edits(&s, &r, "lib/shapes.ls").is_empty());
    // A file moved deeper: its own includes are rewritten.
    let r = rename(&mut s, "lib/shapes.ls", "lib/deep/shapes.ls");
    assert_eq!(
        apply(SHAPES, &edits(&s, &r, "lib/shapes.ls")),
        SHAPES.replace("../util.ls", "../../util.ls")
    );
    s.shutdown();
}

#[test]
fn linked_editing_and_range_formatting() {
    let mut s = Session::start(
        "edit-misc",
        &[
            ("main.ls", MAIN),
            ("lib/shapes.ls", SHAPES),
            ("util.ls", UTIL),
        ],
        json!({ "version": 4 }),
    );
    let r = s.request::<req::LinkedEditingRange>(LinkedEditingRangeParams {
        text_document_position_params: tdp(&s.uri("main.ls"), pos(MAIN, "count)", 0, 0)),
        work_done_progress_params: Default::default(),
    });
    let l: LinkedEditingRanges = serde_json::from_value(r).unwrap();
    assert_eq!(l.ranges.len(), 3);
    // Globals and functions are not linked (they may be used in other files).
    let r = s.request::<req::LinkedEditingRange>(LinkedEditingRangeParams {
        text_document_position_params: tdp(&s.uri("main.ls"), pos(MAIN, "f(count", 0, 0)),
        work_done_progress_params: Default::default(),
    });
    assert!(r.is_null());

    let messy = "function a(){return 1+2}\nfunction b(){return 3+4}\nfunction c(){return 5+6}\n";
    s.change("main.ls", messy);
    let r = s.request::<req::RangeFormatting>(DocumentRangeFormattingParams {
        text_document: TextDocumentIdentifier {
            uri: s.uri("main.ls"),
        },
        range: Range::new(Position::new(1, 0), Position::new(1, 5)),
        options: FormattingOptions {
            tab_size: 4,
            insert_spaces: false,
            ..Default::default()
        },
        work_done_progress_params: Default::default(),
    });
    let edits: Vec<TextEdit> = serde_json::from_value(r).unwrap();
    assert_eq!(
        apply(messy, &edits),
        "function a(){return 1+2}\nfunction b() {\n\treturn 3 + 4\n}\nfunction c(){return 5+6}\n"
    );
    // Inside a class: its members.
    let class = "class K {\n  m(){return 1+2}\n      n(){return 3+4}\n}\nvar x=1\n";
    s.change("main.ls", class);
    let r = s.request::<req::RangeFormatting>(DocumentRangeFormattingParams {
        text_document: TextDocumentIdentifier {
            uri: s.uri("main.ls"),
        },
        range: Range::new(Position::new(2, 8), Position::new(2, 9)),
        options: FormattingOptions {
            tab_size: 4,
            insert_spaces: false,
            ..Default::default()
        },
        work_done_progress_params: Default::default(),
    });
    let edits: Vec<TextEdit> = serde_json::from_value(r).unwrap();
    assert_eq!(
        apply(class, &edits),
        "class K {\n  m(){return 1+2}\n\tn() {\n\t\treturn 3 + 4\n\t}\n}\nvar x=1\n"
    );
    s.shutdown();
}
