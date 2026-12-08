//! The host boundary: how the interpreter calls host functions and how host functions reach
//! back into the running AI.
//!
//! A host implements [`HostFunctions`]: the interpreter calls [`HostFunctions::call`] with the
//! id of the manifest entry, the evaluated arguments and a [`HostVm`] handle on the running
//! AI. The host is passed by `&mut` for the duration of a run ([`crate::Ai::run_turn`]), so
//! its implementation has plain mutable access to its own state (a fight, a test fixture…).
//!
//! Through the [`HostVm`] handle a host function can:
//!
//! * charge operations dynamically and read the version, RAM, random generator, clock and log
//!   ([`HostVm::ctx`]);
//! * call LeekScript function values (callbacks: comparators, summon AIs…) with
//!   [`HostVm::call`], passing **itself** back so that LeekScript code running inside the
//!   callback can call host functions again;
//! * run runtime-library helpers that need a full [`Host`] (rendering, conversions…) with
//!   [`HostVm::with_runtime`];
//! * build result values with [`array`], [`map`] and [`string`] (legacy arrays in versions
//!   1–3).

use leekscript_host::FnId;
use leekscript_runtime::legacy::LegacyArray;
use leekscript_runtime::{Array, Ctx, Host, Map, RuntimeError, Value};

/// The implementation of the host functions of a manifest.
pub trait HostFunctions {
    /// Runs the host function `id` with the evaluated arguments (between the manifest's
    /// minimum and maximum count — fewer in versions 1–2 where a wrong count is only a
    /// warning). The fixed cost has already been charged at the call site; dynamic charges go
    /// through `vm.ctx().charge(n)?`. An `Err` is fatal: it ends the run (turn).
    fn call(
        &mut self,
        id: FnId,
        args: &[Value],
        vm: &mut dyn HostVm,
    ) -> Result<Value, RuntimeError>;
}

/// A host without functions (programs compiled without a manifest).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoHost;

impl HostFunctions for NoHost {
    fn call(&mut self, id: FnId, _: &[Value], _: &mut dyn HostVm) -> Result<Value, RuntimeError> {
        Err(RuntimeError::with_params(
            leekscript_runtime::ErrorCode::UnknownError,
            vec![format!("no host function {id}")],
        ))
    }
}

/// The running AI, as seen by a host function.
pub trait HostVm {
    /// The AI's runtime context: operation counter ([`Ctx::charge`] is the checked charge,
    /// [`Ctx::charge_unchecked`] the unchecked one), language version, strict flag, RAM,
    /// random generator, log and clock.
    fn ctx(&mut self) -> &mut Ctx;

    /// Calls a LeekScript function value with positional arguments (missing ones get their
    /// defaults, extra ones are ignored), paying its entry charges. `host` is the caller
    /// itself, lent back to the AI for the duration of the call.
    fn call(
        &mut self,
        host: &mut dyn HostFunctions,
        f: &Value,
        args: &[Value],
    ) -> Result<Value, RuntimeError>;

    /// The declared parameter count of a function value (`None` when not a function).
    fn param_count(&mut self, f: &Value) -> Option<usize>;

    /// The trace recorded where the last fatal error was raised (`\t▶ AI <file>, line
    /// <n>\n` per frame, innermost first), taken: a host that handles the error of a
    /// [`HostVm::call`] itself (instead of propagating it) reads it here.
    fn take_error_trace(&mut self) -> Option<String> {
        None
    }

    /// Runs `f` with the AI as a runtime-library [`Host`] (e.g. `render::to_lstr`, which may
    /// call a `string()` method), the host lent back for the duration.
    fn with_runtime(
        &mut self,
        host: &mut dyn HostFunctions,
        f: &mut dyn FnMut(&mut dyn Host) -> Result<Value, RuntimeError>,
    ) -> Result<Value, RuntimeError>;
}

/// Builds an array for the AI's version: a dense array in versions 4+, a legacy array with
/// keys 0, 1, … in versions 1–3. Only RAM is accounted (no operation is charged).
pub fn array(ctx: &Ctx, items: Vec<Value>) -> Result<Value, RuntimeError> {
    if ctx.v(4) {
        return Ok(Value::Array(Array::from_vec(&ctx.ram, items)?));
    }
    let a = LegacyArray::new(&ctx.ram)?;
    for v in items {
        a.push_raw(v)?;
    }
    Ok(Value::Legacy(a))
}

/// Builds a map for the AI's version: a map in versions 4+, a legacy array with these keys in
/// versions 1–3. Only RAM is accounted.
pub fn map(ctx: &Ctx, entries: Vec<(Value, Value)>) -> Result<Value, RuntimeError> {
    if ctx.v(4) {
        return Ok(Value::Map(Map::from_entries(&ctx.ram, entries)?));
    }
    let a = LegacyArray::new(&ctx.ram)?;
    for (k, v) in entries {
        a.put(k, v)?;
    }
    Ok(Value::Legacy(a))
}

/// Builds a dense (v4) array whatever the AI's version (some host functions return v4
/// values to v1–3 programs). Only RAM is accounted.
pub fn array_v4(ctx: &Ctx, items: Vec<Value>) -> Result<Value, RuntimeError> {
    Ok(Value::Array(Array::from_vec(&ctx.ram, items)?))
}

/// Argument `i` as received (`null` when absent).
pub fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or_default()
}

/// Argument `i` converted to an integer with the language's integer conversion (`null` and
/// absent arguments are 0; see `leekscript_runtime::convert` for the other conversions).
pub fn int_arg(ctx: &mut Ctx, args: &[Value], i: usize) -> Result<i64, RuntimeError> {
    match args.get(i) {
        None | Some(Value::Null) => Ok(0),
        Some(v) => leekscript_runtime::convert::longint(ctx, v),
    }
}

/// A string value.
pub fn string(s: &str) -> Value {
    Value::from(s)
}
