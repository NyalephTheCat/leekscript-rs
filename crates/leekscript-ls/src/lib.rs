//! A language server for LeekScript (unofficial), versions 1 to 5.
//!
//! Features: diagnostics (parse and analysis, with the official error codes, per file, with
//! `include`s resolved inside the project), hover (types, signatures, costs, constants'
//! values), go to definition, find references, rename, completion (scope-aware names, library
//! and host functions with snippets, members after `.`, keywords of the version), signature
//! help, document symbols, semantic tokens and formatting (through `leekscript-fmt`).
//! Doxygen documentation comments ([`doxygen`]) are rendered in hovers, signature help and
//! completion items. Inlay hints ([`inlay`]) show inferred types and parameter names; code actions ([`actions`])
//! fix common diagnostics and refactor; [`nav`] serves navigation (workspace symbols, type
//! definitions, implementations, call hierarchy, highlights, links, folding, selection ranges).
//!
//! Host functions and constants (e.g. the Leek Wars fight functions) come from a host
//! manifest (the `leekscript-host` JSON format): the toolchain knows nothing about any host.
//! The project configuration (`leekscript.toml`) and the manifest lookup are in [`project`].
//!
//! # Design
//!
//! The server uses `lsp-server` and `lsp-types` (the crates rust-analyzer is built on) with a
//! synchronous main loop: no async runtime is needed, requests are answered in order, and
//! bursts of edits are coalesced before analysing. LeekScript programs are small (a few
//! thousand lines), so a full re-analysis of the affected programs on each change is fast and
//! request cancellation is unnecessary.
//!
//! A file included by another is analysed through the program of every root file that
//! reaches it (the files of the project that nothing includes), so that it sees the names the
//! root declares (classes declared in sibling files included before or after it, their
//! fields and methods, functions and globals); its diagnostics are those of these programs.
//! The include graph ([`graph`]) is cached per file and shared with `lsc check`. The project
//! of a file is the folder of its `leekscript.toml`, else its version-control root, else
//! the workspace folder holding it. When several roots include a file, hover, completion and
//! navigation use the largest program unless the user chose a root
//! (`leekscript.server.setProgramRoot`); `leekscript/programInfo` tells the editor which.

pub mod actions;
pub mod cost;
pub mod docgen;
pub mod docs;
pub mod doxygen;
pub mod edit;
pub mod features;
pub mod fixes;
pub mod gamedata;
pub mod graph;
pub mod index;
pub mod inlay;
pub mod lens;
pub mod lines;
pub mod lints;
pub mod lsxmod;
pub mod lsxview;
pub mod nav;
pub mod program;
pub mod project;
pub mod server;
pub mod uri;
pub mod walk;
pub mod workspace;

pub use server::run;

/// Runs the language server on standard input and output until the client exits.
pub fn run_stdio() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (connection, io) = lsp_server::Connection::stdio();
    server::run(connection)?;
    io.join()?;
    Ok(())
}
