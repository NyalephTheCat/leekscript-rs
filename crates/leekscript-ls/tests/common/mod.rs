//! A test harness: a server over an in-memory connection on a temporary project.

#![allow(dead_code)] // Each test file uses part of it.

use std::path::PathBuf;
use std::thread;

use leekscript_ls::server::{notification, request};
use leekscript_ls::uri::path_to_uri;
use lsp_server::{Connection, Message};
use lsp_types::notification as notif;
use lsp_types::request as req;
use lsp_types::*;
use serde_json::{Value, json};

/// A running server with its project folder.
pub struct Session {
    conn: Connection,
    next: i32,
    /// Notifications received so far.
    pub notes: Vec<lsp_server::Notification>,
    /// Project folder.
    pub dir: PathBuf,
    handle: Option<thread::JoinHandle<Result<(), String>>>,
}

impl Session {
    /// Writes `files` (relative path, text) into a fresh folder named after `name`, starts
    /// the server with `options` as initialization options and opens every `.ls` file.
    pub fn start(name: &str, files: &[(&str, &str)], options: Value) -> Session {
        let s = Session::start_closed(name, files, options);
        for (rel, _) in files {
            if rel.ends_with(".ls") {
                s.open(rel);
            }
        }
        s
    }

    /// Like [`Session::start`], opening no file.
    pub fn start_closed(name: &str, files: &[(&str, &str)], options: Value) -> Session {
        let dir = std::env::temp_dir().join(format!("leekscript-ls-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (rel, text) in files {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        let (server, client) = Connection::memory();
        let handle = thread::spawn(move || leekscript_ls::run(server).map_err(|e| e.to_string()));
        let mut s = Session {
            conn: client,
            next: 0,
            notes: Vec::new(),
            dir,
            handle: Some(handle),
        };
        #[allow(deprecated)]
        let init = s.request::<req::Initialize>(InitializeParams {
            root_uri: Some(path_to_uri(&s.dir)),
            initialization_options: Some(options),
            ..Default::default()
        });
        assert!(init["capabilities"].is_object(), "{init}");
        s.send(notification::<notif::Initialized>(InitializedParams {}));
        s
    }

    /// Sends a request by method name and waits for its result (`{"error": message}` on
    /// error).
    pub fn raw_request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(Message::Request(lsp_server::Request::new(
            id.into(),
            method.to_string(),
            params,
        )));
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

    /// Sends a message.
    pub fn send(&self, m: Message) {
        self.conn.sender.send(m).unwrap();
    }

    /// Sends a request and waits for its result (`{"error": message}` on error).
    pub fn request<R: req::Request>(&mut self, p: R::Params) -> Value {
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

    /// Path of a project file.
    pub fn path(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    /// URI of a project file.
    pub fn uri(&self, rel: &str) -> Uri {
        path_to_uri(&self.path(rel))
    }

    /// Opens a file with its text on disk.
    pub fn open(&self, rel: &str) {
        let path = self.path(rel);
        self.send(notification::<notif::DidOpenTextDocument>(
            DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: path_to_uri(&path),
                    language_id: "leekscript".into(),
                    version: 1,
                    text: std::fs::read_to_string(&path).unwrap(),
                },
            },
        ));
    }

    /// Replaces the text of an open file.
    pub fn change(&self, rel: &str, text: &str) {
        self.send(notification::<notif::DidChangeTextDocument>(
            DidChangeTextDocumentParams {
                text_document: VersionedTextDocumentIdentifier {
                    uri: self.uri(rel),
                    version: 2,
                },
                content_changes: vec![TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text: text.to_string(),
                }],
            },
        ));
    }

    /// Sends a configuration change (`{"leekscript": settings}`).
    pub fn configure(&self, settings: Value) {
        self.send(notification::<notif::DidChangeConfiguration>(
            DidChangeConfigurationParams {
                settings: json!({ "leekscript": settings }),
            },
        ));
    }

    /// The latest diagnostics published for a file.
    pub fn diagnostics(&mut self, rel: &str) -> Vec<Diagnostic> {
        let uri = self.uri(rel);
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
                if p.uri == uri {
                    out = Some(p.diagnostics);
                }
            }
        }
        out.expect("diagnostics published")
    }

    /// Hover text at a position.
    pub fn hover(&mut self, rel: &str, p: Position) -> String {
        let h = self.request::<req::HoverRequest>(HoverParams {
            text_document_position_params: tdp(&self.uri(rel), p),
            work_done_progress_params: Default::default(),
        });
        h["contents"]["value"].as_str().unwrap_or("").to_string()
    }

    /// Stops the server.
    pub fn shutdown(mut self) {
        self.request::<req::Shutdown>(());
        self.send(notification::<notif::Exit>(()));
        self.handle.take().unwrap().join().unwrap().unwrap();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Position of the `nth` occurrence of `needle` in `text`, plus `delta` characters.
pub fn pos(text: &str, needle: &str, nth: usize, delta: u32) -> Position {
    let off = text.match_indices(needle).nth(nth).expect("needle").0;
    let line = text[..off].matches('\n').count() as u32;
    let col = (off - text[..off].rfind('\n').map_or(0, |i| i + 1)) as u32;
    Position::new(line, col + delta)
}

/// A text document position.
pub fn tdp(uri: &Uri, p: Position) -> TextDocumentPositionParams {
    TextDocumentPositionParams {
        text_document: TextDocumentIdentifier { uri: uri.clone() },
        position: p,
    }
}

/// A text document identifier.
pub fn doc(uri: &Uri) -> TextDocumentIdentifier {
    TextDocumentIdentifier { uri: uri.clone() }
}

/// Applies LSP text edits to a text (non-overlapping edits).
pub fn apply(text: &str, edits: &[TextEdit]) -> String {
    let offset = |p: Position| -> usize {
        let mut off = 0;
        for (i, l) in text.split_inclusive('\n').enumerate() {
            if i as u32 == p.line {
                let mut units = 0;
                for (j, c) in l.char_indices() {
                    if units >= p.character {
                        return off + j;
                    }
                    units += c.len_utf16() as u32;
                }
                return off + l.trim_end_matches('\n').len();
            }
            off += l.len();
        }
        text.len()
    };
    let mut edits: Vec<&TextEdit> = edits.iter().collect();
    edits.sort_by_key(|e| std::cmp::Reverse((e.range.start.line, e.range.start.character)));
    let mut out = text.to_string();
    for e in edits {
        let (s, t) = (offset(e.range.start), offset(e.range.end));
        out.replace_range(s..t, &e.new_text);
    }
    out
}
