//! The main loop: message dispatch over an `lsp-server` connection.

use std::collections::BTreeSet;
use std::path::PathBuf;

use lsp_server::{Connection, ErrorCode, Message, Notification, Request, RequestId, Response};
use lsp_types as lsp;
use lsp_types::notification::{self as notif, Notification as _};
use lsp_types::request::{self as req, Request as _};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::features;
use crate::uri::{path_to_uri, uri_to_path};
use crate::workspace::{Workspace, is_source};

/// Result type of the server.
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// The capabilities the server announces.
pub fn capabilities() -> lsp::ServerCapabilities {
    lsp::ServerCapabilities {
        text_document_sync: Some(lsp::TextDocumentSyncCapability::Options(
            lsp::TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(lsp::TextDocumentSyncKind::FULL),
                save: Some(lsp::TextDocumentSyncSaveOptions::Supported(true)),
                ..Default::default()
            },
        )),
        hover_provider: Some(lsp::HoverProviderCapability::Simple(true)),
        inlay_hint_provider: Some(lsp::OneOf::Left(true)),
        workspace_symbol_provider: Some(lsp::OneOf::Left(true)),
        document_range_formatting_provider: Some(lsp::OneOf::Left(true)),
        linked_editing_range_provider: Some(lsp::LinkedEditingRangeServerCapabilities::Simple(
            true,
        )),
        workspace: Some(lsp::WorkspaceServerCapabilities {
            workspace_folders: None,
            file_operations: Some(lsp::WorkspaceFileOperationsServerCapabilities {
                will_rename: Some(lsp::FileOperationRegistrationOptions {
                    filters: vec![
                        lsp::FileOperationFilter {
                            scheme: Some("file".into()),
                            pattern: lsp::FileOperationPattern {
                                glob: "**/*.{ls,leek,lks,lsx}".into(),
                                matches: Some(lsp::FileOperationPatternKind::File),
                                options: None,
                            },
                        },
                        lsp::FileOperationFilter {
                            scheme: Some("file".into()),
                            pattern: lsp::FileOperationPattern {
                                glob: "**/*".into(),
                                matches: Some(lsp::FileOperationPatternKind::Folder),
                                options: None,
                            },
                        },
                    ],
                }),
                ..Default::default()
            }),
        }),
        execute_command_provider: Some(lsp::ExecuteCommandOptions {
            commands: vec![
                LOAD_PROFILE.into(),
                CLEAR_PROFILES.into(),
                DESCRIBE_ERROR.into(),
                SET_PROGRAM_ROOT.into(),
                LSX_GENERATE.into(),
            ],
            work_done_progress_options: Default::default(),
        }),
        code_lens_provider: Some(lsp::CodeLensOptions {
            resolve_provider: Some(false),
        }),
        type_definition_provider: Some(lsp::TypeDefinitionProviderCapability::Simple(true)),
        implementation_provider: Some(lsp::ImplementationProviderCapability::Simple(true)),
        call_hierarchy_provider: Some(lsp::CallHierarchyServerCapability::Simple(true)),
        document_highlight_provider: Some(lsp::OneOf::Left(true)),
        document_link_provider: Some(lsp::DocumentLinkOptions {
            resolve_provider: Some(false),
            work_done_progress_options: Default::default(),
        }),
        folding_range_provider: Some(lsp::FoldingRangeProviderCapability::Simple(true)),
        selection_range_provider: Some(lsp::SelectionRangeProviderCapability::Simple(true)),
        code_action_provider: Some(lsp::CodeActionProviderCapability::Options(
            lsp::CodeActionOptions {
                code_action_kinds: Some(vec![
                    lsp::CodeActionKind::QUICKFIX,
                    lsp::CodeActionKind::REFACTOR_EXTRACT,
                    lsp::CodeActionKind::REFACTOR_REWRITE,
                ]),
                work_done_progress_options: Default::default(),
                resolve_provider: None,
            },
        )),
        definition_provider: Some(lsp::OneOf::Left(true)),
        references_provider: Some(lsp::OneOf::Left(true)),
        document_symbol_provider: Some(lsp::OneOf::Left(true)),
        document_formatting_provider: Some(lsp::OneOf::Left(true)),
        rename_provider: Some(lsp::OneOf::Right(lsp::RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: Default::default(),
        })),
        completion_provider: Some(lsp::CompletionOptions {
            trigger_characters: Some(vec![".".into(), "*".into(), "/".into(), "\"".into()]),
            ..Default::default()
        }),
        signature_help_provider: Some(lsp::SignatureHelpOptions {
            trigger_characters: Some(vec!["(".into(), ",".into()]),
            retrigger_characters: None,
            work_done_progress_options: Default::default(),
        }),
        semantic_tokens_provider: Some(
            lsp::SemanticTokensServerCapabilities::SemanticTokensOptions(
                lsp::SemanticTokensOptions {
                    legend: lsp::SemanticTokensLegend {
                        token_types: features::TOKEN_TYPES.to_vec(),
                        token_modifiers: features::TOKEN_MODIFIERS.to_vec(),
                    },
                    full: Some(lsp::SemanticTokensFullOptions::Bool(true)),
                    range: None,
                    work_done_progress_options: Default::default(),
                },
            ),
        ),
        ..Default::default()
    }
}

/// Runs the server on a connection until `shutdown` / `exit`.
pub fn run(connection: Connection) -> Result<()> {
    let mut caps = serde_json::to_value(capabilities())?;
    // Not in lsp-types' ServerCapabilities.
    caps["typeHierarchyProvider"] = serde_json::Value::Bool(true);
    let (id, init) = connection.initialize_start()?;
    connection.initialize_finish(
        id,
        serde_json::json!({
            "capabilities": caps,
            "serverInfo": { "name": "leekscript-ls", "version": env!("CARGO_PKG_VERSION") },
        }),
    )?;
    let params: lsp::InitializeParams = serde_json::from_value(init)?;
    let mut server = Server {
        ws: Workspace::default(),
        conn: &connection,
        dirty: BTreeSet::new(),
        published: BTreeSet::new(),
        inlay_refresh: params
            .capabilities
            .workspace
            .as_ref()
            .and_then(|w| w.inlay_hint.as_ref())
            .and_then(|i| i.refresh_support)
            .unwrap_or(false),
        next_request: 0,
        lens_refresh: params
            .capabilities
            .workspace
            .as_ref()
            .and_then(|w| w.code_lens.as_ref())
            .and_then(|i| i.refresh_support)
            .unwrap_or(false),
        lens_refresh_due: false,
        last_diagnostics: std::collections::HashMap::new(),
        to_publish: BTreeSet::new(),
        timing: std::env::var_os("LEEKSCRIPT_LS_TIMING").is_some(),
    };
    server.init(&params);
    server.main_loop()
}

struct Server<'c> {
    ws: Workspace,
    conn: &'c Connection,
    /// Files whose programs must be re-analysed.
    dirty: BTreeSet<PathBuf>,
    /// Files with published diagnostics.
    published: BTreeSet<PathBuf>,
    /// Whether the client accepts `workspace/inlayHint/refresh`.
    inlay_refresh: bool,
    /// Counter of the requests sent to the client.
    next_request: i32,
    /// Whether the client accepts `workspace/codeLens/refresh`.
    lens_refresh: bool,
    /// Code lenses changed (a profile was loaded): ask the client to refresh them.
    lens_refresh_due: bool,
    /// Roots of the programs analysed whose diagnostics are not published yet.
    to_publish: BTreeSet<PathBuf>,
    /// The diagnostics last published for each file (unchanged ones are not sent again).
    last_diagnostics: std::collections::HashMap<PathBuf, Vec<lsp::Diagnostic>>,
    /// Log the time each analysis takes to standard error (`LEEKSCRIPT_LS_TIMING` set).
    timing: bool,
}

/// Server command: loads a profile (`lsc run --profile-out`, or a `lab profile --out` report)
/// for the code lenses; arguments: its file, and the project root when the profile does not
/// say.
pub const LOAD_PROFILE: &str = "leekscript.server.loadProfile";
/// Server command: the message of an official error code given by its number (the Leek Wars
/// site's problems); arguments: the number and the parameters. `null` when unknown.
pub const DESCRIBE_ERROR: &str = "leekscript.server.describeError";
/// Server command: forgets the loaded profiles.
pub const CLEAR_PROFILES: &str = "leekscript.server.clearProfiles";
/// Server command: the program root to analyse a file with when several roots include it;
/// arguments: the file's URI and the root's URI (`null`: back to the largest program).
pub const SET_PROGRAM_ROOT: &str = "leekscript.server.setProgramRoot";
/// Server command: compiles the lsx program of a file and writes its LeekScript outputs
/// ([`crate::lsxview::generate`]); arguments: the file's URI, and optionally the output
/// folder (else the user cache folder).
pub const LSX_GENERATE: &str = "leekscript.server.lsxGenerate";
/// Server request: the program of a file (`{ uri }`): its project, its roots (the largest
/// first, with their number of files), the files including it directly, the root in use and
/// the one the user chose.
pub const PROGRAM_INFO: &str = "leekscript/programInfo";

fn params<P: DeserializeOwned>(v: Value) -> Result<P> {
    Ok(serde_json::from_value(v)?)
}

impl Server<'_> {
    fn init(&mut self, p: &lsp::InitializeParams) {
        for f in p.workspace_folders.iter().flatten() {
            if let Some(path) = uri_to_path(&f.uri) {
                self.ws.folders.push(path);
            }
        }
        #[allow(deprecated)] // Older clients only send `rootUri`.
        if self.ws.folders.is_empty()
            && let Some(path) = p.root_uri.as_ref().and_then(uri_to_path)
        {
            self.ws.folders.push(path);
        }
        if let Some(o) = &p.initialization_options {
            let base = self.ws.folders.first().cloned();
            self.ws.settings.apply(o, base.as_deref());
            // `programRoots`: { file URI: root URI }, the roots the user chose.
            if let Some(m) = o.get("programRoots").and_then(Value::as_object) {
                for (file, root) in m {
                    let (Some(f), Some(r)) = (
                        file.parse().ok().as_ref().and_then(uri_to_path),
                        root.as_str()
                            .and_then(|r| r.parse().ok())
                            .as_ref()
                            .and_then(uri_to_path),
                    ) else {
                        continue;
                    };
                    self.ws.pins.insert(f, r);
                }
            }
        }
    }

    fn main_loop(&mut self) -> Result<()> {
        loop {
            let Ok(msg) = self.conn.receiver.recv() else {
                return Ok(());
            };
            if self.handle(msg)? {
                return Ok(());
            }
            // Coalesce bursts of edits before analysing.
            while let Ok(msg) = self.conn.receiver.try_recv() {
                if self.handle(msg)? {
                    return Ok(());
                }
            }
            self.safe_flush()?;
            self.safe_publish()?;
        }
    }

    /// [`Server::publish`], surviving a panic.
    fn safe_publish(&mut self) -> Result<()> {
        match self.guarded("diagnostics", |s| s.publish())? {
            Ok(r) => r,
            Err(_) => {
                self.to_publish.clear();
                Ok(())
            }
        }
    }

    /// Runs `f`, turning a panic into an error logged to the client: a bug in one feature
    /// must not stop the server.
    fn guarded<T>(
        &mut self,
        what: &str,
        f: impl FnOnce(&mut Self) -> T,
    ) -> Result<std::result::Result<T, String>> {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self))) {
            Ok(v) => Ok(Ok(v)),
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".into());
                let text = format!("LeekScript language server: internal error in {what}: {msg}");
                self.notify::<notif::LogMessage>(lsp::LogMessageParams {
                    typ: lsp::MessageType::ERROR,
                    message: text.clone(),
                })?;
                Ok(Err(text))
            }
        }
    }

    /// [`Server::flush`], surviving a panic of the analysis.
    fn safe_flush(&mut self) -> Result<()> {
        match self.guarded("analysis", |s| s.flush())? {
            Ok(r) => r,
            Err(_) => Ok(()),
        }
    }

    /// Handles one message; `true` on `exit`/`shutdown` completion.
    fn handle(&mut self, msg: Message) -> Result<bool> {
        match msg {
            Message::Request(r) => {
                if self.conn.handle_shutdown(&r)? {
                    return Ok(true);
                }
                self.safe_flush()?;
                let id = r.id.clone();
                let method = r.method.clone();
                let resp = match self.guarded(&method, |s| s.request(r))? {
                    Ok(Ok(v)) => Response::new_ok(id, v),
                    Ok(Err(e)) => Response::new_err(id, ErrorCode::RequestFailed as i32, e),
                    Err(e) => Response::new_err(id, ErrorCode::InternalError as i32, e),
                };
                self.conn.sender.send(Message::Response(resp))?;
                // The diagnostics of what the request analysed, once it is answered.
                self.safe_publish()?;
                if std::mem::take(&mut self.lens_refresh_due) && self.lens_refresh {
                    self.next_request += 1;
                    let id = RequestId::from(format!("leekscript-{}", self.next_request));
                    let r = Request::new(id, req::CodeLensRefresh::METHOD.into(), ());
                    self.conn.sender.send(Message::Request(r))?;
                }
            }
            Message::Notification(n) => {
                if n.method == notif::Exit::METHOD {
                    return Ok(true);
                }
                let method = n.method.clone();
                if let Ok(r) = self.guarded(&method, |s| s.notification(n))? {
                    r?;
                }
            }
            Message::Response(_) => {}
        }
        Ok(false)
    }

    fn notify<N: notif::Notification>(&self, p: N::Params) -> Result<()> {
        let n = Notification::new(N::METHOD.to_string(), p);
        self.conn.sender.send(Message::Notification(n))?;
        Ok(())
    }

    fn notification(&mut self, n: Notification) -> Result<()> {
        match n.method.as_str() {
            notif::DidOpenTextDocument::METHOD => {
                let p: lsp::DidOpenTextDocumentParams = params(n.params)?;
                if let Some(path) = uri_to_path(&p.text_document.uri) {
                    self.ws.docs.insert(path.clone(), p.text_document.text);
                    self.dirty.insert(path);
                }
            }
            notif::DidChangeTextDocument::METHOD => {
                let p: lsp::DidChangeTextDocumentParams = params(n.params)?;
                if let Some(path) = uri_to_path(&p.text_document.uri)
                    && let Some(c) = p.content_changes.into_iter().last()
                {
                    self.ws.docs.insert(path.clone(), c.text);
                    self.dirty.insert(path);
                }
            }
            notif::DidCloseTextDocument::METHOD => {
                let p: lsp::DidCloseTextDocumentParams = params(n.params)?;
                if let Some(path) = uri_to_path(&p.text_document.uri) {
                    self.ws.docs.remove(&path);
                    self.dirty.insert(path);
                }
            }
            notif::DidSaveTextDocument::METHOD => {}
            notif::DidChangeConfiguration::METHOD => {
                let p: lsp::DidChangeConfigurationParams = params(n.params)?;
                let s = p.settings.get("leekscript").unwrap_or(&p.settings).clone();
                let base = self.ws.folders.first().cloned();
                let before = self.ws.settings.inlay;
                self.ws.settings.apply(&s, base.as_deref());
                if self.ws.settings.inlay != before && self.inlay_refresh {
                    self.next_request += 1;
                    let id = RequestId::from(format!("leekscript-{}", self.next_request));
                    let r = Request::new(id, req::InlayHintRefreshRequest::METHOD.into(), ());
                    self.conn.sender.send(Message::Request(r))?;
                }
                self.reanalyse_all();
            }
            notif::DidChangeWatchedFiles::METHOD => {
                let p: lsp::DidChangeWatchedFilesParams = params(n.params)?;
                let mut config = false;
                for c in p.changes {
                    if let Some(path) = uri_to_path(&c.uri) {
                        if is_source(&path) {
                            let listing = c.typ != lsp::FileChangeType::CHANGED;
                            // An open file's text comes from the editor: saving it changes
                            // nothing.
                            if !listing && self.ws.docs.contains_key(&path) {
                                continue;
                            }
                            self.ws.graph.changed(&path, listing);
                            self.dirty.insert(path);
                        } else {
                            config = true;
                        }
                    }
                }
                if config {
                    self.reanalyse_all();
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn reanalyse_all(&mut self) {
        let files: Vec<PathBuf> = self
            .ws
            .programs
            .keys()
            .cloned()
            .chain(self.ws.docs.keys().cloned())
            .collect();
        self.ws.programs.clear();
        self.ws.last_good.clear();
        self.ws.graph.clear();
        self.dirty.extend(files);
    }

    /// Re-analyses the dirty files' programs and publishes their diagnostics.
    fn flush(&mut self) -> Result<()> {
        if self.dirty.is_empty() {
            return Ok(());
        }
        let started = std::time::Instant::now();
        let dirty = std::mem::take(&mut self.dirty);
        let mut roots = Vec::new();
        for f in &dirty {
            if !is_source(f)
                || roots.iter().any(|r: &PathBuf| {
                    self.ws
                        .programs
                        .get(r)
                        .is_some_and(|e| e.prog.file_index(f).is_some())
                })
            {
                continue;
            }
            if !f.exists() && !self.ws.docs.contains_key(f) {
                // Deleted: its own program goes, the programs including it report it missing.
                self.ws.programs.remove(f);
                self.ws.last_good.remove(f);
                let including: Vec<PathBuf> = self
                    .ws
                    .programs
                    .iter()
                    .filter(|(_, e)| e.prog.file_index(f).is_some())
                    .map(|(r, _)| r.clone())
                    .collect();
                for r in including {
                    roots.extend(self.ws.analyze(&r));
                }
                continue;
            }
            roots.extend(self.ws.analyze(f));
        }
        // Open files left out of every program (an include of them was removed): their own.
        let orphans: Vec<PathBuf> = self
            .ws
            .docs
            .keys()
            .filter(|d| {
                is_source(d)
                    && !self
                        .ws
                        .programs
                        .values()
                        .any(|e| e.prog.file_index(d).is_some())
            })
            .cloned()
            .collect();
        for d in orphans {
            roots.extend(self.ws.analyze(&d));
        }
        roots.sort();
        roots.dedup();
        if self.timing {
            eprintln!(
                "leekscript-ls: {} program(s) analysed in {:?}",
                roots.len(),
                started.elapsed()
            );
        }
        self.to_publish.extend(roots);
        Ok(())
    }

    /// Publishes the diagnostics of the programs analysed since the last call (after the
    /// pending requests are answered: the editor's own diagnostics take a while on large
    /// programs).
    fn publish(&mut self) -> Result<()> {
        if self.to_publish.is_empty() {
            return Ok(());
        }
        let started = std::time::Instant::now();
        let roots: Vec<PathBuf> = std::mem::take(&mut self.to_publish).into_iter().collect();
        let mut now = BTreeSet::new();
        let mut sent = 0;
        for (path, diags) in features::diagnostics(&self.ws, &roots) {
            now.insert(path.clone());
            if self.last_diagnostics.get(&path) == Some(&diags) {
                continue;
            }
            sent += 1;
            self.last_diagnostics.insert(path.clone(), diags.clone());
            self.notify::<notif::PublishDiagnostics>(lsp::PublishDiagnosticsParams {
                uri: path_to_uri(&path),
                diagnostics: diags,
                version: None,
            })?;
        }
        // Files no longer in any program: clear their diagnostics.
        let stale: Vec<PathBuf> = self
            .published
            .iter()
            .filter(|p| {
                !now.contains(*p)
                    && !self
                        .ws
                        .programs
                        .values()
                        .any(|e| e.prog.file_index(p).is_some())
            })
            .cloned()
            .collect();
        for p in stale {
            self.published.remove(&p);
            self.last_diagnostics.remove(&p);
            self.notify::<notif::PublishDiagnostics>(lsp::PublishDiagnosticsParams {
                uri: path_to_uri(&p),
                diagnostics: Vec::new(),
                version: None,
            })?;
        }
        self.published.extend(now);
        for m in std::mem::take(&mut self.ws.messages) {
            self.notify::<notif::ShowMessage>(lsp::ShowMessageParams {
                typ: lsp::MessageType::WARNING,
                message: m,
            })?;
        }
        if self.timing {
            eprintln!(
                "leekscript-ls: diagnostics of {} program(s) in {:?} ({sent} file(s) sent)",
                roots.len(),
                started.elapsed()
            );
        }
        Ok(())
    }

    fn request(&mut self, r: Request) -> std::result::Result<Value, String> {
        let err = |e: Box<dyn std::error::Error + Send + Sync>| e.to_string();
        let path_of = |u: &lsp::Uri| uri_to_path(u).ok_or_else(|| "not a file URI".to_string());
        let json = |v: Result<Value>| v.map_err(err);
        let ws = &mut self.ws;
        match r.method.as_str() {
            req::HoverRequest::METHOD => {
                let p: lsp::HoverParams = params(r.params).map_err(err)?;
                let tp = p.text_document_position_params;
                let path = path_of(&tp.text_document.uri)?;
                json(to(features::hover(ws, &path, tp.position)))
            }
            req::GotoDefinition::METHOD => {
                let p: lsp::GotoDefinitionParams = params(r.params).map_err(err)?;
                let tp = p.text_document_position_params;
                let path = path_of(&tp.text_document.uri)?;
                let locs = features::definition(ws, &path, tp.position);
                json(to(lsp::GotoDefinitionResponse::Array(locs)))
            }
            req::References::METHOD => {
                let p: lsp::ReferenceParams = params(r.params).map_err(err)?;
                let tp = p.text_document_position;
                let path = path_of(&tp.text_document.uri)?;
                json(to(features::references(
                    ws,
                    &path,
                    tp.position,
                    p.context.include_declaration,
                )))
            }
            req::PrepareRenameRequest::METHOD => {
                let p: lsp::TextDocumentPositionParams = params(r.params).map_err(err)?;
                let path = path_of(&p.text_document.uri)?;
                match features::prepare_rename(ws, &path, p.position) {
                    Some(range) => json(to(lsp::PrepareRenameResponse::Range(range))),
                    None => Err("only names declared in the program can be renamed".into()),
                }
            }
            req::Rename::METHOD => {
                let p: lsp::RenameParams = params(r.params).map_err(err)?;
                let tp = p.text_document_position;
                let path = path_of(&tp.text_document.uri)?;
                let edit = features::rename(ws, &path, tp.position, &p.new_name)?;
                json(to(edit))
            }
            req::Formatting::METHOD => {
                let p: lsp::DocumentFormattingParams = params(r.params).map_err(err)?;
                let path = path_of(&p.text_document.uri)?;
                json(to(features::format(ws, &path)?))
            }
            req::Completion::METHOD => {
                let p: lsp::CompletionParams = params(r.params).map_err(err)?;
                let tp = p.text_document_position;
                let path = path_of(&tp.text_document.uri)?;
                let trigger = p.context.and_then(|c| c.trigger_character);
                let items = match features::include_completion(ws, &path, tp.position) {
                    Some(items) => items,
                    // `/` and `"` only complete include paths.
                    None if matches!(trigger.as_deref(), Some("/" | "\"")) => Vec::new(),
                    None => features::completion(ws, &path, tp.position),
                };
                json(to(lsp::CompletionResponse::Array(items)))
            }
            req::SignatureHelpRequest::METHOD => {
                let p: lsp::SignatureHelpParams = params(r.params).map_err(err)?;
                let tp = p.text_document_position_params;
                let path = path_of(&tp.text_document.uri)?;
                json(to(features::signature_help(ws, &path, tp.position)))
            }
            req::DocumentSymbolRequest::METHOD => {
                let p: lsp::DocumentSymbolParams = params(r.params).map_err(err)?;
                let path = path_of(&p.text_document.uri)?;
                let syms = features::document_symbols(ws, &path);
                json(to(lsp::DocumentSymbolResponse::Nested(syms)))
            }
            req::SemanticTokensFullRequest::METHOD => {
                let p: lsp::SemanticTokensParams = params(r.params).map_err(err)?;
                let path = path_of(&p.text_document.uri)?;
                let data = features::semantic_tokens(ws, &path);
                json(to(lsp::SemanticTokensResult::Tokens(lsp::SemanticTokens {
                    result_id: None,
                    data,
                })))
            }
            req::CodeActionRequest::METHOD => {
                let p: lsp::CodeActionParams = params(r.params).map_err(err)?;
                let path = path_of(&p.text_document.uri)?;
                json(to(crate::actions::code_actions(
                    ws,
                    &path,
                    p.range,
                    &p.context.diagnostics,
                    p.context.only.as_deref(),
                )))
            }
            req::InlayHintRequest::METHOD => {
                let p: lsp::InlayHintParams = params(r.params).map_err(err)?;
                let path = path_of(&p.text_document.uri)?;
                json(to(crate::inlay::inlay_hints(ws, &path, p.range)))
            }
            req::TypeHierarchyPrepare::METHOD => {
                let p: lsp::TypeHierarchyPrepareParams = params(r.params).map_err(err)?;
                let tp = p.text_document_position_params;
                let path = path_of(&tp.text_document.uri)?;
                json(to(crate::nav::prepare_type_hierarchy(
                    ws,
                    &path,
                    tp.position,
                )))
            }
            req::TypeHierarchySupertypes::METHOD => {
                let p: lsp::TypeHierarchySupertypesParams = params(r.params).map_err(err)?;
                json(to(crate::nav::supertypes(ws, &p.item)))
            }
            req::TypeHierarchySubtypes::METHOD => {
                let p: lsp::TypeHierarchySubtypesParams = params(r.params).map_err(err)?;
                json(to(crate::nav::subtypes(ws, &p.item)))
            }
            req::WillRenameFiles::METHOD => {
                let p: lsp::RenameFilesParams = params(r.params).map_err(err)?;
                json(to(crate::edit::will_rename(ws, &p.files)))
            }
            req::LinkedEditingRange::METHOD => {
                let p: lsp::LinkedEditingRangeParams = params(r.params).map_err(err)?;
                let tp = p.text_document_position_params;
                let path = path_of(&tp.text_document.uri)?;
                json(to(crate::edit::linked_editing(ws, &path, tp.position)))
            }
            req::RangeFormatting::METHOD => {
                let p: lsp::DocumentRangeFormattingParams = params(r.params).map_err(err)?;
                let path = path_of(&p.text_document.uri)?;
                json(to(crate::edit::format_range(ws, &path, p.range)?))
            }
            req::ExecuteCommand::METHOD => {
                let p: lsp::ExecuteCommandParams = params(r.params).map_err(err)?;
                match p.command.as_str() {
                    LOAD_PROFILE => {
                        let file = p
                            .arguments
                            .first()
                            .and_then(Value::as_str)
                            .ok_or("missing profile file")?;
                        let root = p.arguments.get(1).and_then(Value::as_str);
                        let profile = crate::cost::Profile::load(
                            std::path::Path::new(file),
                            root.map(std::path::Path::new),
                        )?;
                        ws.profiles.retain(|pr| pr.root != profile.root);
                        ws.profiles.insert(0, profile);
                    }
                    CLEAR_PROFILES => ws.profiles.clear(),
                    LSX_GENERATE => {
                        let file = p
                            .arguments
                            .first()
                            .and_then(Value::as_str)
                            .and_then(|u| u.parse::<lsp::Uri>().ok())
                            .as_ref()
                            .and_then(uri_to_path)
                            .ok_or("missing file")?;
                        let out = p
                            .arguments
                            .get(1)
                            .and_then(Value::as_str)
                            .map(PathBuf::from);
                        let r = crate::lsxview::generate(ws, &file, out.as_deref());
                        // Its warnings, among the diagnostics.
                        let roots: Vec<PathBuf> =
                            ws.builds.iter().map(|b| b.root.clone()).collect();
                        self.to_publish.extend(roots);
                        return r;
                    }
                    SET_PROGRAM_ROOT => {
                        let uri = |i: usize| {
                            p.arguments
                                .get(i)
                                .and_then(Value::as_str)
                                .and_then(|u| u.parse::<lsp::Uri>().ok())
                                .as_ref()
                                .and_then(uri_to_path)
                        };
                        let file = uri(0).ok_or("missing file")?;
                        match uri(1) {
                            Some(root) => ws.pins.insert(file.clone(), root),
                            None => ws.pins.remove(&file),
                        };
                        // Its diagnostics now come from the chosen program only.
                        self.dirty.insert(file);
                        return Ok(Value::Null);
                    }
                    DESCRIBE_ERROR => {
                        let n = p
                            .arguments
                            .first()
                            .and_then(Value::as_u64)
                            .unwrap_or(u64::MAX);
                        let params: Vec<String> = p
                            .arguments
                            .get(1)
                            .and_then(Value::as_array)
                            .map(|a| {
                                a.iter()
                                    .map(|v| v.as_str().map_or_else(|| v.to_string(), String::from))
                                    .collect()
                            })
                            .unwrap_or_default();
                        return Ok(features::describe_ordinal(n, &params)
                            .map_or(Value::Null, Value::String));
                    }
                    c => return Err(format!("unknown command {c}")),
                }
                self.lens_refresh_due = true;
                Ok(Value::Null)
            }
            req::CodeLensRequest::METHOD => {
                let p: lsp::CodeLensParams = params(r.params).map_err(err)?;
                let path = path_of(&p.text_document.uri)?;
                json(to(crate::lens::code_lenses(ws, &path)))
            }
            req::WorkspaceSymbolRequest::METHOD => {
                let p: lsp::WorkspaceSymbolParams = params(r.params).map_err(err)?;
                let syms = crate::nav::workspace_symbols(ws, &p.query);
                json(to(lsp::WorkspaceSymbolResponse::Flat(syms)))
            }
            req::GotoTypeDefinition::METHOD => {
                let p: lsp::GotoDefinitionParams = params(r.params).map_err(err)?;
                let tp = p.text_document_position_params;
                let path = path_of(&tp.text_document.uri)?;
                let locs = crate::nav::type_definition(ws, &path, tp.position);
                json(to(lsp::GotoDefinitionResponse::Array(locs)))
            }
            req::GotoImplementation::METHOD => {
                let p: lsp::GotoDefinitionParams = params(r.params).map_err(err)?;
                let tp = p.text_document_position_params;
                let path = path_of(&tp.text_document.uri)?;
                let locs = crate::nav::implementations(ws, &path, tp.position);
                json(to(lsp::GotoDefinitionResponse::Array(locs)))
            }
            req::DocumentHighlightRequest::METHOD => {
                let p: lsp::DocumentHighlightParams = params(r.params).map_err(err)?;
                let tp = p.text_document_position_params;
                let path = path_of(&tp.text_document.uri)?;
                json(to(crate::nav::document_highlights(ws, &path, tp.position)))
            }
            req::DocumentLinkRequest::METHOD => {
                let p: lsp::DocumentLinkParams = params(r.params).map_err(err)?;
                let path = path_of(&p.text_document.uri)?;
                json(to(crate::nav::document_links(ws, &path)))
            }
            req::FoldingRangeRequest::METHOD => {
                let p: lsp::FoldingRangeParams = params(r.params).map_err(err)?;
                let path = path_of(&p.text_document.uri)?;
                json(to(crate::nav::folding_ranges(ws, &path)))
            }
            req::SelectionRangeRequest::METHOD => {
                let p: lsp::SelectionRangeParams = params(r.params).map_err(err)?;
                let path = path_of(&p.text_document.uri)?;
                json(to(crate::nav::selection_ranges(ws, &path, &p.positions)))
            }
            req::CallHierarchyPrepare::METHOD => {
                let p: lsp::CallHierarchyPrepareParams = params(r.params).map_err(err)?;
                let tp = p.text_document_position_params;
                let path = path_of(&tp.text_document.uri)?;
                json(to(crate::nav::prepare_call_hierarchy(
                    ws,
                    &path,
                    tp.position,
                )))
            }
            req::CallHierarchyIncomingCalls::METHOD => {
                let p: lsp::CallHierarchyIncomingCallsParams = params(r.params).map_err(err)?;
                json(to(crate::nav::incoming_calls(ws, &p.item)))
            }
            req::CallHierarchyOutgoingCalls::METHOD => {
                let p: lsp::CallHierarchyOutgoingCallsParams = params(r.params).map_err(err)?;
                json(to(crate::nav::outgoing_calls(ws, &p.item)))
            }
            PROGRAM_INFO => {
                let uri: lsp::Uri = r
                    .params
                    .get("uri")
                    .and_then(Value::as_str)
                    .and_then(|u| u.parse().ok())
                    .ok_or("missing uri")?;
                let path = path_of(&uri)?;
                let info = ws.program_info(&path);
                let uri_of = |p: &PathBuf| path_to_uri(p).as_str().to_string();
                Ok(serde_json::json!({
                    "project": uri_of(&info.project),
                    "truncated": info.truncated,
                    "roots": info.roots.roots.iter().zip(&info.roots.sizes).map(|(r, n)| {
                        serde_json::json!({ "uri": uri_of(r), "files": n })
                    }).collect::<Vec<_>>(),
                    "includedBy": info.roots.includers.iter().map(uri_of).collect::<Vec<_>>(),
                    "standalone": info.roots.standalone(),
                    "active": info.active.as_ref().map(uri_of),
                    "pinned": info.pinned.as_ref().map(uri_of),
                }))
            }
            other => Err(format!("unsupported request {other}")),
        }
    }
}

fn to<T: serde::Serialize>(v: T) -> Result<Value> {
    Ok(serde_json::to_value(v)?)
}

/// Builds a request message (tests and scripted sessions).
pub fn request<R: req::Request>(id: i32, p: R::Params) -> Message {
    Message::Request(Request::new(RequestId::from(id), R::METHOD.to_string(), p))
}

/// Builds a notification message (tests and scripted sessions).
pub fn notification<N: notif::Notification>(p: N::Params) -> Message {
    Message::Notification(Notification::new(N::METHOD.to_string(), p))
}
