//! Navigation: workspace symbols, type definition, implementations, call hierarchy,
//! highlights, links, folding and selection ranges.

mod common;

use common::{Session, pos, tdp};
use lsp_types::request as req;
use lsp_types::*;
use serde_json::{Value, json};

const MAIN: &str = r#"include("shapes.ls")
// region helpers
/**
 * Twice a number.
 */
function twice(n) {
	return n * 2
}
function both(Shape s) {
	return twice(s.area()) + twice(1)
}
// endregion
var sq = new Square()
var total = both(sq)
total = total + 1
debug(total)
"#;

const SHAPES: &str = r#"class Shape {
	area() { return 0 }
}
class Square extends Shape {
	area() { return 4 }
}
class Circle extends Shape {
	area() { return 3 }
}
"#;

fn locs(v: Value) -> Vec<(String, u32)> {
    let l: Vec<Location> = serde_json::from_value(v).unwrap_or_default();
    l.into_iter()
        .map(|l| {
            (
                l.uri.as_str().rsplit('/').next().unwrap().to_string(),
                l.range.start.line,
            )
        })
        .collect()
}

#[test]
fn navigation() {
    let mut s = Session::start(
        "nav",
        &[("main.ls", MAIN), ("shapes.ls", SHAPES)],
        json!({ "version": 4 }),
    );
    let main = s.uri("main.ls");

    // Workspace symbols, fuzzy.
    let r = s.request::<req::WorkspaceSymbolRequest>(WorkspaceSymbolParams {
        query: "sqr".into(),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let names: Vec<&str> = r
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Square"], "{r}");
    let r = s.request::<req::WorkspaceSymbolRequest>(WorkspaceSymbolParams {
        query: "".into(),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let names: Vec<&str> = r
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["name"].as_str().unwrap())
        .collect();
    for n in ["Shape", "Square", "Circle", "twice", "both", "area"] {
        assert!(names.contains(&n), "{n} in {names:?}");
    }

    // Type definition of a variable: its class.
    let r = s.request::<req::GotoTypeDefinition>(GotoDefinitionParams {
        text_document_position_params: tdp(&main, pos(MAIN, "sq)", 0, 0)),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    assert_eq!(locs(r), [("shapes.ls".to_string(), 3)]);

    // Implementations: overrides of a method, subclasses of a class.
    let r = s.request::<req::GotoImplementation>(GotoDefinitionParams {
        text_document_position_params: tdp(&main, pos(MAIN, "area()", 0, 0)),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let mut l = locs(r);
    l.sort();
    assert_eq!(
        l,
        [("shapes.ls".to_string(), 4), ("shapes.ls".to_string(), 7)]
    );
    let r = s.request::<req::GotoImplementation>(GotoDefinitionParams {
        text_document_position_params: tdp(&main, pos(MAIN, "Shape s", 0, 0)),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    assert_eq!(locs(r).len(), 2);

    // Highlights: writes for the declaration and assignment, reads elsewhere.
    let r = s.request::<req::DocumentHighlightRequest>(DocumentHighlightParams {
        text_document_position_params: tdp(&main, pos(MAIN, "total)", 0, 0)),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let h: Vec<DocumentHighlight> = serde_json::from_value(r).unwrap();
    let writes = h
        .iter()
        .filter(|h| h.kind == Some(DocumentHighlightKind::WRITE))
        .count();
    let reads = h
        .iter()
        .filter(|h| h.kind == Some(DocumentHighlightKind::READ))
        .count();
    assert_eq!((h.len(), writes, reads), (4, 2, 2), "{h:?}");

    // Links: include paths.
    let r = s.request::<req::DocumentLinkRequest>(DocumentLinkParams {
        text_document: TextDocumentIdentifier { uri: main.clone() },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let links: Vec<DocumentLink> = serde_json::from_value(r).unwrap();
    assert_eq!(links.len(), 1);
    assert!(
        links[0]
            .target
            .as_ref()
            .unwrap()
            .as_str()
            .ends_with("/shapes.ls")
    );
    assert_eq!(links[0].range.start, Position::new(0, 9));

    // Folding: the region, the doc comment, function bodies.
    let r = s.request::<req::FoldingRangeRequest>(FoldingRangeParams {
        text_document: TextDocumentIdentifier { uri: main.clone() },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let f: Vec<FoldingRange> = serde_json::from_value(r).unwrap();
    let has = |a: u32, b: u32, k: Option<FoldingRangeKind>| {
        f.iter()
            .any(|r| r.start_line == a && r.end_line == b && r.kind == k)
    };
    assert!(has(1, 11, Some(FoldingRangeKind::Region)), "{f:?}");
    assert!(has(2, 4, Some(FoldingRangeKind::Comment)), "{f:?}");
    assert!(
        f.iter().any(|r| r.start_line == 5 && r.kind.is_none()),
        "{f:?}"
    );

    // Selection ranges grow outwards: name, call, sum, return, body, function.
    let r = s.request::<req::SelectionRangeRequest>(SelectionRangeParams {
        text_document: TextDocumentIdentifier { uri: main.clone() },
        positions: vec![pos(MAIN, "area())", 0, 1)],
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let sel: Vec<SelectionRange> = serde_json::from_value(r).unwrap();
    let mut chain = Vec::new();
    let mut cur = Some(&sel[0]);
    while let Some(c) = cur {
        chain.push(c.range);
        cur = c.parent.as_deref();
    }
    for w in chain.windows(2) {
        assert!(
            w[1].start <= w[0].start && w[0].end <= w[1].end && w[0] != w[1],
            "{chain:?}"
        );
    }
    assert_eq!(chain[0].start, pos(MAIN, "area())", 0, 0));
    assert!(chain.len() >= 5, "{chain:?}");

    // Call hierarchy on `twice`: called twice from `both`; `both` calls `twice` and `area`.
    let r = s.request::<req::CallHierarchyPrepare>(CallHierarchyPrepareParams {
        text_document_position_params: tdp(&main, pos(MAIN, "twice(n)", 0, 0)),
        work_done_progress_params: Default::default(),
    });
    let items: Vec<CallHierarchyItem> = serde_json::from_value(r).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "twice");
    let r = s.request::<req::CallHierarchyIncomingCalls>(CallHierarchyIncomingCallsParams {
        item: items[0].clone(),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let inc: Vec<CallHierarchyIncomingCall> = serde_json::from_value(r).unwrap();
    assert_eq!(inc.len(), 1, "{inc:?}");
    assert_eq!(inc[0].from.name, "both");
    assert_eq!(inc[0].from_ranges.len(), 2);
    let r = s.request::<req::CallHierarchyPrepare>(CallHierarchyPrepareParams {
        text_document_position_params: tdp(&main, pos(MAIN, "both(Shape", 0, 0)),
        work_done_progress_params: Default::default(),
    });
    let items: Vec<CallHierarchyItem> = serde_json::from_value(r).unwrap();
    let r = s.request::<req::CallHierarchyOutgoingCalls>(CallHierarchyOutgoingCallsParams {
        item: items[0].clone(),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let out: Vec<CallHierarchyOutgoingCall> = serde_json::from_value(r).unwrap();
    let mut names: Vec<&str> = out.iter().map(|c| c.to.name.as_str()).collect();
    names.sort();
    assert!(
        names.contains(&"twice") && names.iter().any(|n| n.contains("area")),
        "{names:?}"
    );
    s.shutdown();
}
