//! Doxygen comments: hover, signature help, completion and semantic tokens.

mod common;

use common::{Session, pos, tdp};
use lsp_types::request as req;
use lsp_types::*;
use serde_json::json;

const MAIN: &str = r#"include("geo.ls")
/**
 * @brief Adds two numbers.
 * @details Integers only.
 * @param a the first one
 * @param b the second one
 * @return the sum
 * @warning Overflows silently.
 * @see Geo.reach(), sub
 */
function add(a, b) {
	return a + b
}
/// Subtracts.
function sub(a, b) { return a - b }
var total = add(1, 2) ///< The total.
class Animal {
	/** @brief Its cry. */
	cry() { return "..." }
}
class Dog extends Animal {
	cry() { return "woof" }
}
var d = new Dog()
debug(d.cry() + total + sub(3, 1) + Geo.SIDE + add(1, )
"#;

const GEO: &str = r#"/**
 * @file geo.ls
 * @brief The map.
 */
/** @brief Map helpers (never instantiated). */
class Geo {
	static integer SIDE = 17;   ///< Half-width.
	/**
	 * @brief Cells reachable from a cell.
	 * @param cell the start
	 */
	static reach(cell) { return [cell] }
}
"#;

#[test]
fn doxygen_comments() {
    let mut s = Session::start(
        "doxygen",
        &[("main.ls", MAIN), ("geo.ls", GEO)],
        json!({ "version": 4 }),
    );
    // Only the unfinished call `add(1, )` is reported.
    let d = s.diagnostics("main.ls");
    assert!(d.iter().all(|d| d.range.start.line == 24), "{d:?}");

    // Hover: signature, then brief, details, parameters, result, callouts, links.
    let h = s.hover("main.ls", pos(MAIN, "add(1", 0, 0));
    assert!(h.starts_with("```leekscript\nfunction add(a, b)"), "{h}");
    let doc = h.split_once("---").expect("documentation").1;
    assert!(
        doc.trim_start()
            .starts_with("Adds two numbers.\n\nIntegers only."),
        "{h}"
    );
    assert!(
        doc.contains("**Parameters**\n- `a` — the first one\n- `b` — the second one"),
        "{h}"
    );
    assert!(doc.contains("**Returns** the sum"), "{h}");
    assert!(doc.contains("> **Warning:** Overflows silently."), "{h}");
    let geo_uri = s.uri("geo.ls");
    assert!(
        doc.contains(&format!("[`Geo.reach()`]({}#L12,", geo_uri.as_str())),
        "{h}"
    );
    assert!(doc.contains("[`sub`]("), "{h}");
    // `///` and `///<` comments.
    assert!(
        s.hover("main.ls", pos(MAIN, "sub(3", 0, 0))
            .ends_with("Subtracts.")
    );
    assert!(
        s.hover("main.ls", pos(MAIN, "total +", 0, 0))
            .ends_with("The total.")
    );
    assert!(
        s.hover("main.ls", pos(MAIN, "SIDE +", 0, 0))
            .ends_with("Half-width.")
    );
    // The class comment, not the file comment before it.
    let h = s.hover("main.ls", pos(MAIN, "Geo.SIDE", 0, 0));
    assert!(h.ends_with("Map helpers (never instantiated)."), "{h}");
    // A parameter: its `@param` paragraph.
    let h = s.hover("main.ls", pos(MAIN, "a + b", 0, 0));
    assert!(h.ends_with("the first one"), "{h}");
    // An override without a comment shows the overridden method's.
    let h = s.hover("main.ls", pos(MAIN, "cry() +", 0, 0));
    assert!(h.ends_with("Its cry."), "{h}");

    // Signature help: the summary and the active parameter's paragraph.
    let sh = s.request::<req::SignatureHelpRequest>(SignatureHelpParams {
        text_document_position_params: tdp(&s.uri("main.ls"), pos(MAIN, "add(1, )", 0, 7)),
        work_done_progress_params: Default::default(),
        context: None,
    });
    let sig = &sh["signatures"][0];
    assert_eq!(sh["activeParameter"], 1);
    let summary = sig["documentation"]["value"].as_str().unwrap();
    assert!(summary.starts_with("Adds two numbers."), "{summary}");
    assert!(!summary.contains("Parameters"), "{summary}");
    assert_eq!(
        sig["parameters"][1]["documentation"]["value"],
        "the second one"
    );

    // Completion items carry the brief.
    let items = s.request::<req::Completion>(CompletionParams {
        text_document_position: tdp(&s.uri("main.ls"), pos(MAIN, "debug", 0, 0)),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
        context: None,
    });
    let find = |label: &str| {
        items
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["label"] == label)
            .unwrap_or_else(|| panic!("{label}"))
            .clone()
    };
    assert_eq!(find("add")["documentation"]["value"], "Adds two numbers.");
    assert_eq!(
        find("Geo")["documentation"]["value"],
        "Map helpers (never instantiated)."
    );
    assert_eq!(find("total")["documentation"]["value"], "The total.");

    // Semantic tokens: commands are documentation keywords, documented names parameters.
    let t = s.request::<req::SemanticTokensFullRequest>(SemanticTokensParams {
        text_document: TextDocumentIdentifier {
            uri: s.uri("main.ls"),
        },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let data: Vec<u32> = serde_json::from_value(t["data"].clone()).unwrap();
    let (mut line, mut col) = (0, 0);
    let mut toks = Vec::new();
    for c in data.chunks(5) {
        if c[0] > 0 {
            col = 0;
        }
        line += c[0];
        col += c[1];
        let text: String = MAIN
            .lines()
            .nth(line as usize)
            .unwrap()
            .chars()
            .skip(col as usize)
            .take(c[2] as usize)
            .collect();
        toks.push((text, c[3], c[4]));
    }
    let doc_bit = 1 << 5;
    assert!(
        toks.contains(&("@brief".to_string(), 7, doc_bit)),
        "{toks:?}"
    );
    assert!(toks.contains(&("@param".to_string(), 7, doc_bit)));
    assert!(toks.contains(&("a".to_string(), 4, doc_bit)));
    assert!(toks.contains(&("/// Subtracts.".to_string(), 10, doc_bit)));

    s.shutdown();
}
