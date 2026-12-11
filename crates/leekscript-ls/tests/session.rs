//! A scripted JSON-RPC session against the server over an in-memory connection, on a small
//! multi-file project with a host manifest.

use std::path::{Path, PathBuf};
use std::thread;

use leekscript_ls::server::{notification, request};
use leekscript_ls::uri::path_to_uri;
use lsp_server::{Connection, Message};
use lsp_types::notification as notif;
use lsp_types::request as req;
use lsp_types::*;
use serde_json::{Value, json};

const MAIN: &str = r#"include("lib/util.ls")
class Point {
	x = 0
	y
	constructor(x, y) { this.x = x; this.y = y }
	norm() { return sqrt(this.x * this.x + this.y * this.y) }
	static origin() { return new Point(0, 0) }
}
var p = new Point(3, 4)
var n = p.norm()
var total = add(n, 2)
debug(total + PI + getLife() + MAX_LIFE)
"#;

const UTIL: &str = "global COUNT = 0\nfunction add(a, b) {\n\tCOUNT++\n\treturn a + b\n}\n";

const BAD: &str = "var x = unknownThing\nreturn x\n";

const MANIFEST: &str = r#"{"name": "test", "version": "1",
  "functions": [{"id": 1, "name": "getLife", "params": [{"name": "entity", "type": "integer | null"}],
                 "min_args": 0, "return": "integer", "cost": 15}],
  "constants": [{"name": "MAX_LIFE", "value": 100}]}"#;

struct Client {
    conn: Connection,
    next: i32,
    notes: Vec<lsp_server::Notification>,
}

impl Client {
    fn send(&self, m: Message) {
        self.conn.sender.send(m).unwrap();
    }

    fn request<R: req::Request>(&mut self, p: R::Params) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(request::<R>(id, p));
        loop {
            match self.conn.receiver.recv().unwrap() {
                Message::Response(r) if r.id == id.into() => {
                    if let Some(e) = r.error {
                        return json!({ "error": e.message });
                    }
                    return r.result.unwrap_or(Value::Null);
                }
                Message::Notification(n) => self.notes.push(n),
                _ => {}
            }
        }
    }

    /// Waits for the diagnostics of `uri` (the latest published).
    fn diagnostics(&mut self, uri: &Uri) -> Vec<Diagnostic> {
        // Two request round trips guarantee the analysis has run (before the first answer)
        // and its diagnostics have been published (after it, so before the second answer).
        for _ in 0..2 {
            self.request::<req::DocumentSymbolRequest>(DocumentSymbolParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            });
        }
        let mut out = None;
        for n in &self.notes {
            if n.method == "textDocument/publishDiagnostics" {
                let p: PublishDiagnosticsParams = serde_json::from_value(n.params.clone()).unwrap();
                if &p.uri == uri {
                    out = Some(p.diagnostics);
                }
            }
        }
        out.expect("diagnostics published")
    }
}

fn fixture() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("leekscript-ls-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    std::fs::create_dir_all(dir.join(".leekscript")).unwrap();
    std::fs::write(dir.join("main.ls"), MAIN).unwrap();
    std::fs::write(dir.join("lib/util.ls"), UTIL).unwrap();
    std::fs::write(dir.join("bad.ls"), BAD).unwrap();
    std::fs::write(dir.join(".leekscript/manifest.json"), MANIFEST).unwrap();
    std::fs::write(dir.join("leekscript.toml"), "version = 4\n").unwrap();
    dir
}

/// Position of the `nth` occurrence of `needle` in `text`, plus `delta` characters.
fn pos(text: &str, needle: &str, nth: usize, delta: u32) -> Position {
    let off = text.match_indices(needle).nth(nth).expect("needle").0;
    let line = text[..off].matches('\n').count() as u32;
    let col = (off - text[..off].rfind('\n').map_or(0, |i| i + 1)) as u32;
    Position::new(line, col + delta)
}

fn tdp(uri: &Uri, p: Position) -> TextDocumentPositionParams {
    TextDocumentPositionParams {
        text_document: TextDocumentIdentifier { uri: uri.clone() },
        position: p,
    }
}

fn open(c: &Client, path: &Path) {
    c.send(notification::<notif::DidOpenTextDocument>(
        DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri: path_to_uri(path),
                language_id: "leekscript".into(),
                version: 1,
                text: std::fs::read_to_string(path).unwrap(),
            },
        },
    ));
}

#[test]
#[allow(clippy::mutable_key_type)] // `Uri` keys: hashed by their text.
fn scripted_session() {
    let dir = fixture();
    let (server, client) = Connection::memory();
    let handle = thread::spawn(move || leekscript_ls::run(server).map_err(|e| e.to_string()));
    let mut c = Client {
        conn: client,
        next: 0,
        notes: Vec::new(),
    };
    #[allow(deprecated)]
    let init = c.request::<req::Initialize>(InitializeParams {
        root_uri: Some(path_to_uri(&dir)),
        initialization_options: Some(json!({ "version": 4, "strict": false })),
        ..Default::default()
    });
    assert!(init["capabilities"]["hoverProvider"].as_bool().unwrap());
    c.send(notification::<notif::Initialized>(InitializedParams {}));

    let main = dir.join("main.ls");
    let util = dir.join("lib/util.ls");
    let bad = dir.join("bad.ls");
    let (mu, uu, bu) = (path_to_uri(&main), path_to_uri(&util), path_to_uri(&bad));
    open(&c, &main);
    open(&c, &util);
    open(&c, &bad);

    // Diagnostics: the program (main + util) is clean; util alone would not know nothing
    // wrong either; bad.ls has an unknown name with its official code.
    assert_eq!(c.diagnostics(&mu), vec![]);
    let d = c.diagnostics(&bu);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(
        d[0].code,
        Some(NumberOrString::String(
            "UNKNOWN_VARIABLE_OR_FUNCTION".into()
        ))
    );
    assert_eq!(d[0].range.start, Position::new(0, 8));

    // Hover: a host function, a constant, a user function from an included file, a variable.
    let h = c.request::<req::HoverRequest>(HoverParams {
        text_document_position_params: tdp(&mu, pos(MAIN, "getLife", 0, 1)),
        work_done_progress_params: Default::default(),
    });
    let text = h["contents"]["value"].as_str().unwrap();
    assert!(
        text.contains("getLife(entity: integer | null?) → integer"),
        "{text}"
    );
    assert!(text.contains("cost 15"), "{text}");
    let h = c.request::<req::HoverRequest>(HoverParams {
        text_document_position_params: tdp(&mu, pos(MAIN, "MAX_LIFE", 0, 1)),
        work_done_progress_params: Default::default(),
    });
    assert!(
        h["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("MAX_LIFE = 100")
    );
    let h = c.request::<req::HoverRequest>(HoverParams {
        text_document_position_params: tdp(&mu, pos(MAIN, "PI", 0, 0)),
        work_done_progress_params: Default::default(),
    });
    assert!(
        h["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("PI = 3.14159")
    );
    let h = c.request::<req::HoverRequest>(HoverParams {
        text_document_position_params: tdp(&mu, pos(MAIN, "sqrt", 0, 0)),
        work_done_progress_params: Default::default(),
    });
    assert!(
        h["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("sqrt(real) → real")
    );
    let h = c.request::<req::HoverRequest>(HoverParams {
        text_document_position_params: tdp(&mu, pos(MAIN, "p = new", 0, 0)),
        work_done_progress_params: Default::default(),
    });
    assert!(
        h["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("var p: Point"),
        "{h}"
    );

    // Definition across files: `add` in main → util.ls.
    let d = c.request::<req::GotoDefinition>(GotoDefinitionParams {
        text_document_position_params: tdp(&mu, pos(MAIN, "add(", 0, 1)),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let locs: Vec<Location> = serde_json::from_value(d).unwrap();
    assert_eq!(locs.len(), 1);
    assert_eq!(locs[0].uri, uu);
    assert_eq!(locs[0].range.start, pos(UTIL, "add", 0, 0));
    // Method through a typed variable: `p.norm()` → the method declaration.
    let d = c.request::<req::GotoDefinition>(GotoDefinitionParams {
        text_document_position_params: tdp(&mu, pos(MAIN, "norm()", 1, 1)),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let locs: Vec<Location> = serde_json::from_value(d).unwrap();
    assert_eq!(locs[0].range.start, pos(MAIN, "norm", 0, 0));

    // References of the field `x` (declaration, `this.x` ×3).
    let r = c.request::<req::References>(ReferenceParams {
        text_document_position: tdp(&mu, pos(MAIN, "x = 0", 0, 0)),
        context: ReferenceContext {
            include_declaration: true,
        },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let locs: Vec<Location> = serde_json::from_value(r).unwrap();
    assert_eq!(locs.len(), 4, "{locs:?}");
    // References of the global COUNT from the included file.
    let r = c.request::<req::References>(ReferenceParams {
        text_document_position: tdp(&uu, pos(UTIL, "COUNT", 1, 0)),
        context: ReferenceContext {
            include_declaration: true,
        },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let locs: Vec<Location> = serde_json::from_value(r).unwrap();
    assert_eq!(locs.len(), 2);

    // Completion: scope-aware names, library, host, keywords; members after `.`.
    let items = c.request::<req::Completion>(CompletionParams {
        text_document_position: tdp(&mu, pos(MAIN, "debug", 0, 0)),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
        context: None,
    });
    let labels: Vec<&str> = items
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["label"].as_str().unwrap())
        .collect();
    for want in [
        "p", "n", "total", "add", "COUNT", "Point", "getLife", "MAX_LIFE", "sqrt", "PI", "while",
    ] {
        assert!(labels.contains(&want), "missing {want}");
    }
    assert!(!labels.contains(&"match"), "v5 keyword offered in v4");
    let get_life = items
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["label"] == "add")
        .unwrap();
    assert_eq!(get_life["insertText"], "add(${1:a}, ${2:b})$0");
    // Members of `p` while typing `p.`.
    let edited = format!("{MAIN}p.");
    c.send(notification::<notif::DidChangeTextDocument>(
        DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: mu.clone(),
                version: 2,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: edited.clone(),
            }],
        },
    ));
    let items = c.request::<req::Completion>(CompletionParams {
        text_document_position: tdp(&mu, pos(&edited, "p.", 1, 2)),
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
        context: None,
    });
    let mut labels: Vec<&str> = items
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["label"].as_str().unwrap())
        .collect();
    labels.sort();
    assert_eq!(labels, ["norm", "x", "y"]);
    // A syntax error is reported while typing.
    assert!(!c.diagnostics(&mu).is_empty());
    c.send(notification::<notif::DidChangeTextDocument>(
        DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: mu.clone(),
                version: 3,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: MAIN.to_string(),
            }],
        },
    ));
    assert_eq!(c.diagnostics(&mu), vec![]);

    // Signature help inside `add(n, |`.
    let s = c.request::<req::SignatureHelpRequest>(SignatureHelpParams {
        text_document_position_params: tdp(&mu, pos(MAIN, "2)", 0, 0)),
        work_done_progress_params: Default::default(),
        context: None,
    });
    assert_eq!(s["signatures"][0]["label"], "add(a, b) → any");
    assert_eq!(s["activeParameter"], 1);

    // Document symbols: the class with its members, the variables.
    let syms = c.request::<req::DocumentSymbolRequest>(DocumentSymbolParams {
        text_document: TextDocumentIdentifier { uri: mu.clone() },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let names: Vec<&str> = syms
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Point", "p", "n", "total"]);
    assert_eq!(syms[0]["children"].as_array().unwrap().len(), 5);
    let syms = c.request::<req::DocumentSymbolRequest>(DocumentSymbolParams {
        text_document: TextDocumentIdentifier { uri: uu.clone() },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    assert_eq!(syms.as_array().unwrap().len(), 2);

    // Semantic tokens: one per resolved name of main.ls.
    let t = c.request::<req::SemanticTokensFullRequest>(SemanticTokensParams {
        text_document: TextDocumentIdentifier { uri: mu.clone() },
        work_done_progress_params: Default::default(),
        partial_result_params: Default::default(),
    });
    let data = t["data"].as_array().unwrap();
    assert!(data.len() >= 5 * 20, "{} values", data.len());

    // Rename the global across files.
    let prep = c.request::<req::PrepareRenameRequest>(tdp(&uu, pos(UTIL, "COUNT", 0, 0)));
    assert_eq!(prep["start"]["line"], 0);
    let e = c.request::<req::Rename>(RenameParams {
        text_document_position: tdp(&mu, pos(MAIN, "add(", 0, 0)),
        new_name: "plus".into(),
        work_done_progress_params: Default::default(),
    });
    let edit: WorkspaceEdit = serde_json::from_value(e).unwrap();
    let changes = edit.changes.unwrap();
    assert_eq!(changes[&mu].len(), 1);
    assert_eq!(changes[&uu].len(), 1);
    let e = c.request::<req::Rename>(RenameParams {
        text_document_position: tdp(&mu, pos(MAIN, "sqrt", 0, 0)),
        new_name: "plus".into(),
        work_done_progress_params: Default::default(),
    });
    assert!(e.get("error").is_some(), "library names cannot be renamed");
    let e = c.request::<req::Rename>(RenameParams {
        text_document_position: tdp(&mu, pos(MAIN, "add(", 0, 0)),
        new_name: "while".into(),
        work_done_progress_params: Default::default(),
    });
    assert!(e.get("error").is_some(), "keywords are not names");

    // Formatting returns edits or nothing, never an error on valid code.
    let f = c.request::<req::Formatting>(DocumentFormattingParams {
        text_document: TextDocumentIdentifier { uri: uu.clone() },
        options: Default::default(),
        work_done_progress_params: Default::default(),
    });
    assert!(f.is_array() || f.is_null(), "{f}");

    // Shutdown.
    c.request::<req::Shutdown>(());
    c.send(notification::<notif::Exit>(()));
    handle.join().unwrap().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
