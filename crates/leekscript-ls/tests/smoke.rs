//! Smoke test on a real AI, enabled by `LEEKSCRIPT_LS_SMOKE=<folder>:<entry file>` (and
//! optionally `LEEKSCRIPT_LS_MANIFEST=<manifest.json>`). Prints counts only, never source.

use std::path::PathBuf;
use std::thread;
use std::time::Instant;

use leekscript_ls::server::{notification, request};
use leekscript_ls::uri::path_to_uri;
use lsp_server::{Connection, Message};
use lsp_types::notification as notif;
use lsp_types::request as req;
use lsp_types::*;
use serde_json::{Value, json};

fn call<R: req::Request>(c: &Connection, id: i32, p: R::Params, notes: &mut Vec<Value>) -> Value {
    c.sender.send(request::<R>(id, p)).unwrap();
    loop {
        match c.receiver.recv().unwrap() {
            Message::Response(r) if r.id == id.into() => return r.result.unwrap_or(Value::Null),
            Message::Notification(n) => notes.push(json!({"method": n.method, "params": n.params})),
            _ => {}
        }
    }
}

#[test]
#[allow(deprecated)] // `root_uri`
fn smoke() {
    let Ok(spec) = std::env::var("LEEKSCRIPT_LS_SMOKE") else {
        return;
    };
    let (dir, entry) = spec.split_once(':').expect("<folder>:<entry>");
    let dir = PathBuf::from(dir);
    let entry_path = dir.join(entry);
    let manifest = std::env::var("LEEKSCRIPT_LS_MANIFEST").ok();
    let (server, c) = Connection::memory();
    let handle = thread::spawn(move || leekscript_ls::run(server).map_err(|e| e.to_string()));
    let mut notes = Vec::new();
    let t0 = Instant::now();
    call::<req::Initialize>(
        &c,
        1,
        InitializeParams {
            root_uri: Some(path_to_uri(&dir)),
            initialization_options: Some(json!({ "manifestPath": manifest })),
            ..Default::default()
        },
        &mut notes,
    );
    c.sender
        .send(notification::<notif::Initialized>(InitializedParams {}))
        .unwrap();
    let text = std::fs::read_to_string(&entry_path).unwrap();
    let uri = path_to_uri(&entry_path);
    c.sender
        .send(notification::<notif::DidOpenTextDocument>(
            DidOpenTextDocumentParams {
                text_document: TextDocumentItem {
                    uri: uri.clone(),
                    language_id: "leekscript".into(),
                    version: 1,
                    text: text.clone(),
                },
            },
        ))
        .unwrap();
    let tdi = TextDocumentIdentifier { uri: uri.clone() };
    let syms = call::<req::DocumentSymbolRequest>(
        &c,
        2,
        DocumentSymbolParams {
            text_document: tdi.clone(),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        },
        &mut notes,
    );
    let analysed = t0.elapsed();
    let (mut files, mut errors, mut warnings) = (0, 0, 0);
    let mut codes = std::collections::BTreeMap::new();
    for n in &notes {
        if n["method"] == "textDocument/publishDiagnostics" {
            files += 1;
            for d in n["params"]["diagnostics"].as_array().unwrap() {
                if d["severity"] == 1 {
                    errors += 1;
                } else {
                    warnings += 1;
                }
                *codes
                    .entry(d["code"].as_str().unwrap_or("").to_string())
                    .or_insert(0) += 1;
            }
        }
        if n["method"] == "window/showMessage" {
            println!("message: {}", n["params"]["message"]);
        }
    }
    println!(
        "initialize+analysis: {analysed:?}; diagnostics: {files} files, {errors} errors, {warnings} warnings {codes:?}"
    );
    println!("document symbols: {}", syms.as_array().map_or(0, Vec::len));
    // Hover and definition on every identifier start of every source file of the folder.
    let mut files_list = Vec::new();
    let mut stack = vec![dir.clone()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "ls" || x == "leek") {
                files_list.push(p);
            }
        }
    }
    let (mut total, mut hovers, mut defs, mut cross) = (0, 0, 0, 0);
    let mut positions = Vec::new();
    let t1 = Instant::now();
    let mut id = 10;
    for file in &files_list {
        let ftext = std::fs::read_to_string(file).unwrap();
        let fdoc = TextDocumentIdentifier {
            uri: path_to_uri(file),
        };
        positions.clear();
        for (line_no, line) in ftext.lines().enumerate() {
            let mut prev = ' ';
            let mut col = 0u32;
            for ch in line.chars() {
                if (ch.is_alphabetic() || ch == '_') && !(prev.is_alphanumeric() || prev == '_') {
                    positions.push(Position::new(line_no as u32, col));
                }
                prev = ch;
                col += ch.len_utf16() as u32;
            }
        }
        total += positions.len();
        for p in &positions {
            let tp = TextDocumentPositionParams {
                text_document: fdoc.clone(),
                position: *p,
            };
            id += 2;
            let h = call::<req::HoverRequest>(
                &c,
                id,
                HoverParams {
                    text_document_position_params: tp.clone(),
                    work_done_progress_params: Default::default(),
                },
                &mut notes,
            );
            if !h.is_null() {
                hovers += 1;
            }
            let d = call::<req::GotoDefinition>(
                &c,
                id + 1,
                GotoDefinitionParams {
                    text_document_position_params: tp,
                    work_done_progress_params: Default::default(),
                    partial_result_params: Default::default(),
                },
                &mut notes,
            );
            if let Some(a) = d.as_array()
                && !a.is_empty()
            {
                defs += 1;
                if a[0]["uri"] != json!(fdoc.uri.as_str()) {
                    cross += 1;
                }
            }
        }
    }
    println!(
        "files: {}; identifier starts: {total}; hover: {hovers}; definition: {defs} ({cross} into other files); {:?}",
        files_list.len(),
        t1.elapsed()
    );
    positions = text
        .lines()
        .enumerate()
        .map(|(i, l)| Position::new(i as u32, l.len() as u32))
        .collect();
    let last = positions.last().copied().unwrap_or(Position::new(0, 0));
    let items = call::<req::Completion>(
        &c,
        1_000_000,
        CompletionParams {
            text_document_position: TextDocumentPositionParams {
                text_document: tdi.clone(),
                position: last,
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
            context: None,
        },
        &mut notes,
    );
    let tokens = call::<req::SemanticTokensFullRequest>(
        &c,
        1_000_001,
        SemanticTokensParams {
            text_document: tdi.clone(),
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        },
        &mut notes,
    );
    println!(
        "completion items: {}; semantic tokens: {}",
        items.as_array().map_or(0, Vec::len),
        tokens["data"].as_array().map_or(0, |d| d.len() / 5)
    );
    call::<req::Shutdown>(&c, 1_000_002, (), &mut notes);
    c.sender.send(notification::<notif::Exit>(())).unwrap();
    handle.join().unwrap().unwrap();
    assert_eq!(errors, 0, "errors in a real AI");
}
