//! WebAssembly bindings of the LeekScript toolchain (unofficial), for browsers and Node:
//! parse, check, format and run programs, and persistent AIs.
//!
//! A thin layer over `leekscript-json`: every function takes a plain JS object (the JSON
//! request) and returns a plain JS object (the JSON response), converted with `JSON.stringify`
//! / `JSON.parse`, so the output is exactly the JSON layer's. Bad requests and failed
//! operations throw an `Error`.
//!
//! ```js
//! import * as ls from "./pkg/leekscript_wasm.js";
//! ls.run({ source: "return 1 + 2" }).result;          // "3"
//! ls.check({ source: "return x" }).diagnostics[0].code; // "UNKNOWN_VARIABLE_OR_FUNCTION"
//! ```
//!
//! See `docs/bindings.md` for building the package.

use js_sys::JSON;
use leekscript_json::{AiSession, ApiError};
use wasm_bindgen::prelude::*;

fn error(e: ApiError) -> JsError {
    JsError::new(&e.to_string())
}

/// `JSON.stringify` of a request.
fn stringify(request: &JsValue) -> Result<String, JsError> {
    let text = JSON::stringify(request).map_err(|_| JsError::new("request is not JSON"))?;
    Ok(String::from(text))
}

/// `JSON.parse` of a response.
fn parse_response(text: &str) -> Result<JsValue, JsError> {
    JSON::parse(text).map_err(|_| JsError::new("response is not JSON"))
}

fn call(request: &JsValue, f: fn(&str) -> Result<String, ApiError>) -> Result<JsValue, JsError> {
    let text = f(&stringify(request)?).map_err(error)?;
    parse_response(&text)
}

/// Parses a program: `{source, name?, files?, version?, strict?}` → syntax diagnostics.
#[wasm_bindgen]
pub fn parse(request: JsValue) -> Result<JsValue, JsError> {
    call(&request, leekscript_json::parse_json)
}

/// Analyses a program: `{source, name?, files?, version?, strict?, manifest?}` → every
/// diagnostic with its position.
#[wasm_bindgen]
pub fn check(request: JsValue) -> Result<JsValue, JsError> {
    call(&request, leekscript_json::check_json)
}

/// Formats a file: `{source, version?, config?}` → `{formatted, changed}`; throws on syntax
/// errors.
#[wasm_bindgen]
pub fn format(request: JsValue) -> Result<JsValue, JsError> {
    call(&request, leekscript_json::format_json)
}

/// Compiles and runs a snippet: `{source, version?, strict?, max_ops?, max_ram?, max_depth?,
/// seed?, manifest?}` → `{result, ops, ram, error, diagnostics, logs}`.
#[wasm_bindgen]
pub fn run(request: JsValue) -> Result<JsValue, JsError> {
    call(&request, leekscript_json::run_json)
}

/// The toolchain version.
#[wasm_bindgen]
pub fn version() -> String {
    leekscript_json::VERSION.to_owned()
}

/// A persistent AI (globals persist between turns), without host functions.
#[wasm_bindgen]
pub struct Ai {
    session: AiSession,
    check: String,
}

#[wasm_bindgen]
impl Ai {
    /// Compiles `{source, name?, files?, version?, strict?, manifest?, seed?, max_ram?,
    /// max_depth?}`; throws if the request is bad or the program does not compile (the error
    /// message names the first error; [`check`] gives every diagnostic).
    #[wasm_bindgen(constructor)]
    pub fn new(request: JsValue) -> Result<Ai, JsError> {
        let (session, check) =
            leekscript_json::ai_new_json(&stringify(&request)?).map_err(error)?;
        match session {
            Some(session) => Ok(Ai { session, check }),
            None => Err(JsError::new(&format!("program does not compile: {check}"))),
        }
    }

    /// The program's diagnostics (`check` response).
    #[wasm_bindgen(getter)]
    pub fn diagnostics(&self) -> Result<JsValue, JsError> {
        parse_response(&self.check)
    }

    /// Runs one turn with an operation budget → `{result, ops, ram, error, logs, trace}`.
    #[wasm_bindgen(js_name = runTurn)]
    pub fn run_turn(&mut self, budget: f64) -> Result<JsValue, JsError> {
        let turn = self.session.run_turn(budget as i64);
        parse_response(&leekscript_json::response(&turn))
    }
}
