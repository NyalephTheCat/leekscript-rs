//! Python bindings of the LeekScript toolchain (unofficial): the `leekscript` module.
//!
//! A thin layer over `leekscript-json`: keyword arguments become the JSON request, the JSON
//! response becomes a dict (`json.loads`), so the output is exactly the JSON layer's. The
//! `*_json` functions take and return JSON text. Bad requests raise `ValueError`, failed
//! operations `leekscript.LeekScriptError`. The GIL is released while the toolchain works.
//!
//! ```python
//! import leekscript
//! leekscript.run("return 1 + 2")["result"]            # '3'
//! leekscript.check("return x")["diagnostics"][0]["code"]  # 'UNKNOWN_VARIABLE_OR_FUNCTION'
//! ```
//!
//! Built with maturin (`pyproject.toml`); see `docs/bindings.md`.

use leekscript_json::{AiSession, ApiError, ErrorKind};
use pyo3::exceptions::{PyException, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;

pyo3::create_exception!(
    leekscript,
    LeekScriptError,
    PyException,
    "A LeekScript operation failed (formatting a file with syntax errors, an AI that does not compile)."
);

fn py_err(e: ApiError) -> PyErr {
    match e.kind {
        ErrorKind::BadRequest => PyValueError::new_err(e.message),
        ErrorKind::Failed => LeekScriptError::new_err(e.message),
    }
}

/// The JSON request `{"source": source, **options}`.
fn request(py: Python<'_>, source: &str, options: Option<&Bound<'_, PyDict>>) -> PyResult<String> {
    let dict = match options {
        Some(o) => o.copy()?,
        None => PyDict::new(py),
    };
    dict.set_item("source", source)?;
    py.import("json")?
        .call_method1("dumps", (dict,))?
        .extract::<String>()
}

/// `json.loads` of a response.
fn loads<'py>(py: Python<'py>, text: &str) -> PyResult<Bound<'py, PyAny>> {
    py.import("json")?.call_method1("loads", (text,))
}

/// Runs a JSON operation without the GIL.
fn call(py: Python<'_>, text: String, f: fn(&str) -> Result<String, ApiError>) -> PyResult<String> {
    py.detach(move || f(&text)).map_err(py_err)
}

/// Parses a program (syntax diagnostics). Options: `name`, `files`, `version`, `strict`.
#[pyfunction]
#[pyo3(signature = (source, **options))]
fn parse<'py>(
    py: Python<'py>,
    source: &str,
    options: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyAny>> {
    let out = call(
        py,
        request(py, source, options)?,
        leekscript_json::parse_json,
    )?;
    loads(py, &out)
}

/// Analyses a program (every diagnostic). Options: `name`, `files`, `version`, `strict`,
/// `manifest`.
#[pyfunction]
#[pyo3(signature = (source, **options))]
fn check<'py>(
    py: Python<'py>,
    source: &str,
    options: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyAny>> {
    let out = call(
        py,
        request(py, source, options)?,
        leekscript_json::check_json,
    )?;
    loads(py, &out)
}

/// Formats a file. Options: `version`, `config`.
#[pyfunction]
#[pyo3(signature = (source, **options))]
fn format<'py>(
    py: Python<'py>,
    source: &str,
    options: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyAny>> {
    let out = call(
        py,
        request(py, source, options)?,
        leekscript_json::format_json,
    )?;
    loads(py, &out)
}

/// Compiles and runs a snippet. Options: `version`, `strict`, `max_ops`, `max_ram`,
/// `max_depth`, `seed`, `manifest`.
#[pyfunction]
#[pyo3(signature = (source, **options))]
fn run<'py>(
    py: Python<'py>,
    source: &str,
    options: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyAny>> {
    let out = call(py, request(py, source, options)?, leekscript_json::run_json)?;
    loads(py, &out)
}

/// [`parse`] on JSON text.
#[pyfunction]
fn parse_json(py: Python<'_>, request: String) -> PyResult<String> {
    call(py, request, leekscript_json::parse_json)
}

/// [`check`] on JSON text.
#[pyfunction]
fn check_json(py: Python<'_>, request: String) -> PyResult<String> {
    call(py, request, leekscript_json::check_json)
}

/// [`format`] on JSON text.
#[pyfunction]
fn format_json(py: Python<'_>, request: String) -> PyResult<String> {
    call(py, request, leekscript_json::format_json)
}

/// [`run`] on JSON text.
#[pyfunction]
fn run_json(py: Python<'_>, request: String) -> PyResult<String> {
    call(py, request, leekscript_json::run_json)
}

/// A persistent AI without host functions: globals persist between turns.
#[pyclass(unsendable, module = "leekscript")]
struct Ai {
    session: AiSession,
    check: String,
}

#[pymethods]
impl Ai {
    /// Compiles the program. Options: `name`, `files`, `version`, `strict`, `manifest`,
    /// `seed`, `max_ram`, `max_depth`. Raises `LeekScriptError(message, diagnostics)` if it
    /// does not compile.
    #[new]
    #[pyo3(signature = (source, **options))]
    fn new(py: Python<'_>, source: &str, options: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let (session, check) =
            leekscript_json::ai_new_json(&request(py, source, options)?).map_err(py_err)?;
        match session {
            Some(session) => Ok(Ai { session, check }),
            None => Err(LeekScriptError::new_err((
                "program does not compile",
                loads(py, &check)?.unbind(),
            ))),
        }
    }

    /// The program's diagnostics (the `check` response).
    #[getter]
    fn diagnostics<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        loads(py, &self.check)
    }

    /// Runs one turn with an operation budget.
    fn run_turn<'py>(&mut self, py: Python<'py>, budget: i64) -> PyResult<Bound<'py, PyAny>> {
        loads(py, &self.run_turn_json(budget))
    }

    /// [`Ai::run_turn`] returning JSON text.
    fn run_turn_json(&mut self, budget: i64) -> String {
        leekscript_json::response(&self.session.run_turn(budget))
    }
}

/// The `leekscript` module.
#[pymodule]
#[pyo3(name = "leekscript")]
fn leekscript_module(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(parse, m)?)?;
    m.add_function(wrap_pyfunction!(check, m)?)?;
    m.add_function(wrap_pyfunction!(format, m)?)?;
    m.add_function(wrap_pyfunction!(run, m)?)?;
    m.add_function(wrap_pyfunction!(parse_json, m)?)?;
    m.add_function(wrap_pyfunction!(check_json, m)?)?;
    m.add_function(wrap_pyfunction!(format_json, m)?)?;
    m.add_function(wrap_pyfunction!(run_json, m)?)?;
    m.add_class::<Ai>()?;
    m.add("LeekScriptError", m.py().get_type::<LeekScriptError>())?;
    m.add("__version__", leekscript_json::VERSION)?;
    Ok(())
}
