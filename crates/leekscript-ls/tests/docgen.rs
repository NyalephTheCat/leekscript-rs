//! Documentation skeletons offered after `/**`.

mod common;

use common::{Session, pos, tdp};
use lsp_types::request as req;
use lsp_types::*;
use serde_json::json;

const MAIN: &str = r#"function dist(integer a, b) {
	return a + 1
}

class Unit {
	integer cell

	constructor(c) { this.cell = c }

	static integer count(Array units) { return 0 }

	move(to) { this.cell = to }
}
var u = new Unit(3)
debug(dist(1, 2))
"#;

/// The text of the skeleton offered after a `/**` (closed by ` */` like VS Code does) inserted
/// on its own line before `line`.
fn skeleton(s: &mut Session, line: u32, indent: &str) -> Option<String> {
    let mut lines: Vec<&str> = MAIN.lines().collect();
    let stub = format!("{indent}/** */");
    lines.insert(line as usize, &stub);
    let text = lines.join("\n") + "\n";
    s.change("main.ls", &text);
    let p = Position::new(line, indent.len() as u32 + 3);
    let r = s.request::<req::Completion>(CompletionParams {
        text_document_position: tdp(&s.uri("main.ls"), p),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
        context: None,
    });
    let items: Vec<CompletionItem> = serde_json::from_value(r).unwrap_or_default();
    let item = items.into_iter().find(|i| i.label == "/** */")?;
    let Some(CompletionTextEdit::Edit(e)) = item.text_edit else {
        panic!("no edit")
    };
    assert_eq!(e.range.start, Position::new(line, indent.len() as u32));
    assert_eq!(e.range.end, Position::new(line, stub.len() as u32));
    assert_eq!(item.insert_text_format, Some(InsertTextFormat::SNIPPET));
    Some(e.new_text)
}

#[test]
fn documentation_skeletons() {
    let mut s = Session::start("docgen", &[("main.ls", MAIN)], json!({ "version": 4 }));
    s.open("main.ls");
    let _ = pos(MAIN, "dist", 0, 0);
    // A function: written and inferred parameter types, the inferred return type.
    assert_eq!(
        skeleton(&mut s, 0, "").as_deref(),
        Some(
            "/**\n * @brief ${1}\n * @param a (integer) ${2}\n * @param b ${3}\n * @return (integer) ${4}\n */"
        )
    );
    // A class.
    assert_eq!(
        skeleton(&mut s, 4, "").as_deref(),
        Some("/**\n * @brief ${1}\n */")
    );
    // A constructor, indented: the comment's lines too.
    assert_eq!(
        skeleton(&mut s, 7, "\t").as_deref(),
        Some("/**\n\t * @brief ${1}\n\t * @param c ${2}\n\t */")
    );
    // A static method with a declared return type.
    assert_eq!(
        skeleton(&mut s, 9, "\t").as_deref(),
        Some(
            "/**\n\t * @brief ${1}\n\t * @param units (Array) ${2}\n\t * @return (integer) ${3}\n\t */"
        )
    );
    // A method returning nothing.
    assert_eq!(
        skeleton(&mut s, 11, "\t").as_deref(),
        Some("/**\n\t * @brief ${1}\n\t * @param to ${2}\n\t */")
    );
    // Not above a declaration.
    assert_eq!(skeleton(&mut s, 14, ""), None);
    s.shutdown();
}
