//! Flow narrowing in the editor: diagnostics, hover and completion use the narrowed types;
//! the `narrowing` setting switches back to the reference compiler's diagnostics.

mod common;

use common::{Session, pos, tdp};
use lsp_types::request as req;
use lsp_types::*;
use serde_json::json;

const MAIN: &str = "// @strict\nclass N { N? next = null; integer v = 0 }\nfunction maybe() -> N? { return null }\nN? n = maybe()\nif (n) {\n\tinteger z = n.v\n\tdebug(n.next)\n}\n";

fn codes(d: &[Diagnostic]) -> Vec<String> {
    d.iter()
        .filter_map(|d| match &d.code {
            Some(NumberOrString::String(c)) if !c.starts_with("UNUSED_") => Some(c.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn narrowed_types_in_the_editor() {
    let mut s = Session::start("narrowing", &[("main.ls", MAIN)], json!({ "version": 4 }));
    s.open("main.ls");
    assert!(codes(&s.diagnostics("main.ls")).is_empty());
    // Hover: the narrowed type where the check holds, the declared one elsewhere.
    let inside = s.hover("main.ls", pos(MAIN, "n.v", 0, 0));
    assert!(inside.contains("N") && !inside.contains("N?"), "{inside}");
    let outside = s.hover("main.ls", pos(MAIN, "if (n)", 0, 4));
    assert!(outside.contains("N?"), "{outside}");
    // Completion after the narrowed variable lists the class members.
    let r = s.request::<req::Completion>(CompletionParams {
        text_document_position: tdp(&s.uri("main.ls"), pos(MAIN, "n.next", 0, 2)),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
        context: None,
    });
    let items: Vec<CompletionItem> = match serde_json::from_value(r).unwrap() {
        CompletionResponse::Array(a) => a,
        CompletionResponse::List(l) => l.items,
    };
    assert!(items.iter().any(|i| i.label == "next"));
    // The reference compiler's narrowing: `if (n)` does not narrow.
    s.configure(json!({ "narrowing": false }));
    assert!(
        codes(&s.diagnostics("main.ls")).contains(&"DANGEROUS_CONVERSION_VARIABLE".to_string())
    );
    s.shutdown();
}
