//! The non-fight standard library (stdlib spec) and its registry.
//!
//! Every function is a [`NativeFn`] taking the host and the evaluated arguments. It
//! implements the *generic wrapper* of stdlib §1.2: overloads are selected by run-time type
//! tests, and the fallback overload converts its arguments (§1.3); a failed conversion makes
//! the call return the default value of the fallback's return type (§1.4). The fixed cost of a
//! function (operations §4.2, [`FnDef::cost`]) is a *static* cost charged by the interpreter
//! at the enclosing statement — except when the function is called through a function value
//! ([`call_value`]), which charges it on entry. Dynamic charges (operations §3) are applied
//! inside the implementations.

use std::rc::Rc;

use crate::convert::{longint, real};
use crate::ctx::{Host, log_error};
use crate::error::{ErrorCode, RuntimeError};
use crate::lstr::LStr;
use crate::render::to_lstr;
use crate::value::{Array, Interval, Map, Set, Value};

pub mod array;
pub mod interval;
pub mod legacy;
pub mod map;
pub mod number;
pub mod set;
pub mod string;
pub mod system;
pub mod value;

mod registry;

pub use registry::{FUNCTIONS, constant};

/// Registry name of the run-time read wrapped around a computed file argument of a host
/// function ([`system::runtime_file_content`]): not an identifier, so no program can call it
/// and editors do not list it ([`FnDef::is_internal`]).
pub const RUNTIME_FILE_CONTENT: &str = "#fileContent";

/// The registry entry of [`RUNTIME_FILE_CONTENT`].
pub fn runtime_file_content_def() -> &'static FnDef {
    FUNCTIONS
        .iter()
        .find(|d| d.name == RUNTIME_FILE_CONTENT)
        .expect("registered")
}

/// Signature of a native library function.
pub type NativeFn = fn(&mut dyn Host, &[Value]) -> Result<Value, RuntimeError>;

/// Receiver kinds of v5 methods (`a.push(x)`, `s.length()`, `x.abs()`…).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Receiver {
    /// Arrays.
    Array,
    /// Maps.
    Map,
    /// Sets.
    Set,
    /// Strings.
    String,
    /// Numbers (integer, real, big integer).
    Number,
    /// Intervals.
    Interval,
}

impl Receiver {
    /// The receiver kind of a value, if methods apply to it.
    pub fn of(v: &Value) -> Option<Receiver> {
        match v {
            Value::Array(_) => Some(Receiver::Array),
            Value::Map(_) => Some(Receiver::Map),
            Value::Set(_) => Some(Receiver::Set),
            Value::Str(_) => Some(Receiver::String),
            Value::Int(_) | Value::Real(_) | Value::Big(_) => Some(Receiver::Number),
            Value::Interval(_) => Some(Receiver::Interval),
            _ => None,
        }
    }
}

/// A registered library function.
#[derive(Clone, Copy)]
pub struct FnDef {
    /// Free-function name (registry name).
    pub name: &'static str,
    /// Minimum argument count.
    pub min_args: usize,
    /// Maximum argument count.
    pub max_args: usize,
    /// Fixed (static) operation cost.
    pub cost: i64,
    /// Minimum language version (`FUNCTION_NOT_AVAILABLE` below).
    pub since: u8,
    /// Maximum language version (`REMOVED_FUNCTION` above) and its replacement.
    pub until: Option<(u8, Option<&'static str>)>,
    /// v5 namespace class (`Array`, `Map`, `Set`, `String`, `Math`, `Interval`, `JSON`,
    /// `System`, `Value`).
    pub class: Option<&'static str>,
    /// v5 method receiver kind.
    pub receiver: Option<Receiver>,
    /// Whether the free form is still available in v5.
    pub free_v5: bool,
    /// v5 method / namespace name when different from `name`.
    pub alias: Option<&'static str>,
    /// Implementation (`None` for v1–3-only functions not implemented by this crate).
    pub imp: Option<NativeFn>,
    /// Implementation used when the function is called through a function value, when it
    /// differs (stdlib §1.6).
    pub value_imp: Option<NativeFn>,
    /// Implementation for versions 1–3 (legacy arrays), when it differs.
    pub legacy: Option<NativeFn>,
}

impl std::fmt::Debug for FnDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FnDef({})", self.name)
    }
}

impl FnDef {
    /// An internal entry no program can name ([`RUNTIME_FILE_CONTENT`]).
    pub fn is_internal(&self) -> bool {
        self.name.starts_with('#')
    }

    /// The v5 method / namespace name.
    pub fn method_name(&self) -> &'static str {
        self.alias.unwrap_or(self.name)
    }

    /// The implementation for a language version (v1–3 use [`FnDef::legacy`] when set).
    pub fn imp_for(&self, version: u8) -> Option<NativeFn> {
        if version < 4 && self.legacy.is_some() {
            self.legacy
        } else {
            self.imp
        }
    }

    fn version_ok(&self, version: u8) -> bool {
        version >= self.since && self.until.is_none_or(|(u, _)| version <= u)
    }
}

/// Result of a free-function lookup.
#[derive(Debug, Clone)]
pub enum Lookup {
    /// Callable.
    Found(&'static FnDef),
    /// Exists from a later version (`FUNCTION_NOT_AVAILABLE`).
    NotAvailable,
    /// Removed in this version (`REMOVED_FUNCTION` / `REMOVED_FUNCTION_REPLACEMENT`).
    Removed {
        /// Replacement name to suggest, if any.
        replacement: Option<String>,
    },
    /// Not a library function.
    Unknown,
}

/// Looks up a free function by name for a language version.
pub fn lookup(name: &str, version: u8) -> Lookup {
    let Some(def) = FUNCTIONS.iter().find(|d| d.name == name) else {
        return Lookup::Unknown;
    };
    if version < def.since {
        return Lookup::NotAvailable;
    }
    if let Some((u, repl)) = def.until
        && version > u
    {
        // Follow replacement chains to a name valid in the target version.
        let mut r = repl.map(str::to_string);
        let mut guard = 0;
        while let Some(n) = r.clone() {
            guard += 1;
            match FUNCTIONS.iter().find(|d| d.name == n) {
                Some(d) if !d.version_ok(version) && guard < 8 => {
                    r = d.until.and_then(|(_, x)| x).map(str::to_string);
                }
                _ => break,
            }
        }
        return Lookup::Removed { replacement: r };
    }
    if version >= 5 && !def.free_v5 {
        // Spec §1.13: the free form is REMOVED_FUNCTION_REPLACEMENT pointing to the method /
        // namespace form; rendered here as `Class.name`.
        let replacement = def.class.map(|c| format!("{c}.{}", def.method_name()));
        return Lookup::Removed { replacement };
    }
    Lookup::Found(def)
}

/// Looks up a v5 method `receiver.name(…)` (receiver passed as first argument).
pub fn lookup_method(receiver: Receiver, name: &str, version: u8) -> Option<&'static FnDef> {
    if version < 5 {
        return None;
    }
    FUNCTIONS
        .iter()
        .find(|d| d.receiver == Some(receiver) && d.method_name() == name && d.version_ok(version))
}

/// Looks up a v5 namespace function `Class.name(…)` (`Number` is an alias of `Math`).
pub fn lookup_static(class: &str, name: &str, version: u8) -> Option<&'static FnDef> {
    if version < 5 {
        return None;
    }
    let class = if class == "Number" { "Math" } else { class };
    FUNCTIONS
        .iter()
        .find(|d| d.class == Some(class) && d.method_name() == name && d.version_ok(version))
}

/// Calls a library function by name (direct call: no fixed-cost charge).
pub fn call(h: &mut dyn Host, name: &str, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(def) = FUNCTIONS.iter().find(|d| d.name == name) else {
        return Err(RuntimeError::with_params(
            ErrorCode::UnknownError,
            vec![format!("unknown function {name}")],
        ));
    };
    let version = h.ctx().version.0;
    match def.imp_for(version) {
        Some(f) => f(h, args),
        None => Ok(Value::Null),
    }
}

/// Calls a system function used as a value (stdlib §1.6): charges its fixed cost, returns
/// null when fewer arguments than its minimum arity are supplied, ignores extra arguments.
pub fn call_value(h: &mut dyn Host, name: &str, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(def) = FUNCTIONS.iter().find(|d| d.name == name) else {
        return Ok(Value::Null);
    };
    h.ctx().charge(def.cost)?;
    if args.len() < def.min_args {
        return Ok(Value::Null);
    }
    let args = &args[..args.len().min(def.max_args)];
    let version = h.ctx().version.0;
    match def.value_imp.or(def.imp_for(version)) {
        Some(f) => f(h, args),
        None => Ok(Value::Null),
    }
}

// ---------------------------------------------------------------------------------------------
// Argument helpers (stdlib §1.3)

/// Argument `i`, null when absent.
pub fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or_default()
}

/// Logs `WRONG_ARGUMENT_TYPE(index, value, type, expected)`, `index` rendered as given: the
/// library numbers arguments from 1 (`count('x')` reports `1`), user functions from 0.
pub fn wrong_argument(
    h: &mut dyn Host,
    index: usize,
    v: &Value,
    expected: &str,
) -> Result<(), RuntimeError> {
    // Spec §1.3: parameters are (argument index, value, its type, expected type).
    log_error(
        h,
        ErrorCode::WrongArgumentType,
        &[
            // Oracle: the index is rendered without charge.
            Value::from(index.to_string().as_str()),
            v.clone(),
            Value::from(v.type_name().as_str()),
            Value::from(expected),
        ],
    )
}

fn null_numeric(
    h: &mut dyn Host,
    i: usize,
    v: &Value,
    expected: &str,
) -> Result<bool, RuntimeError> {
    if v.is_null() && h.ctx().v(5) {
        if h.ctx().strict {
            return Err(RuntimeError::with_params(
                ErrorCode::WrongArgumentType,
                vec![
                    (i + 1).to_string(),
                    "null".into(),
                    "null".into(),
                    expected.into(),
                ],
            ));
        }
        wrong_argument(h, i + 1, v, expected)?;
        return Ok(true);
    }
    Ok(false)
}

/// An `integer` parameter: *to-integer*; `None` (→ default result) for a v5 null.
pub fn int_param(h: &mut dyn Host, args: &[Value], i: usize) -> Result<Option<i64>, RuntimeError> {
    let v = arg(args, i);
    if null_numeric(h, i, &v, "integer")? {
        return Ok(None);
    }
    Ok(Some(longint(h.ctx(), &v)?))
}

/// A `real` parameter: *to-real*; `None` (→ default result) for a v5 null.
pub fn real_param(h: &mut dyn Host, args: &[Value], i: usize) -> Result<Option<f64>, RuntimeError> {
    let v = arg(args, i);
    if null_numeric(h, i, &v, "real")? {
        return Ok(None);
    }
    Ok(Some(real(h.ctx(), &v)?))
}

/// A `string` parameter: *to-string* (internal rendering, never fails).
pub fn str_param(h: &mut dyn Host, args: &[Value], i: usize) -> Result<LStr, RuntimeError> {
    let v = arg(args, i);
    to_lstr(h, &v)
}

/// An `array` (v4+) parameter: logs `WRONG_ARGUMENT_TYPE` and returns `None` otherwise.
pub fn array_param(
    h: &mut dyn Host,
    args: &[Value],
    i: usize,
) -> Result<Option<Rc<Array>>, RuntimeError> {
    match arg(args, i) {
        Value::Array(a) => Ok(Some(a)),
        other => {
            wrong_argument(h, i + 1, &other, "Array (V4+)")?;
            Ok(None)
        }
    }
}

/// A `map` parameter: logs `WRONG_ARGUMENT_TYPE` and returns `None` otherwise.
pub fn map_param(
    h: &mut dyn Host,
    args: &[Value],
    i: usize,
) -> Result<Option<Rc<Map>>, RuntimeError> {
    match arg(args, i) {
        Value::Map(m) => Ok(Some(m)),
        other => {
            wrong_argument(h, i + 1, &other, "Map")?;
            Ok(None)
        }
    }
}

/// A `function` parameter (functions and class values): logs `WRONG_ARGUMENT_TYPE` and
/// returns `None` otherwise.
pub fn fn_param(h: &mut dyn Host, args: &[Value], i: usize) -> Result<Option<Value>, RuntimeError> {
    match arg(args, i) {
        v @ (Value::Function(_) | Value::Class(_)) => Ok(Some(v)),
        other => {
            wrong_argument(h, i + 1, &other, "Function")?;
            Ok(None)
        }
    }
}

fn null_deref(kind: &str) -> RuntimeError {
    // Spec §1.3 (Open): a null set/interval argument reaches the implementation and fails
    // with a host NullPointerException, mapped to IMPOSSIBLE_CAST(null, type).
    RuntimeError::host(ErrorCode::ImpossibleCast, vec!["null".into(), kind.into()])
}

/// A `set` parameter: another kind silently gives `None` (default result); null is fatal.
pub fn set_param(args: &[Value], i: usize) -> Result<Option<Rc<Set>>, RuntimeError> {
    match arg(args, i) {
        Value::Set(s) => Ok(Some(s)),
        Value::Null => Err(null_deref("Set")),
        _ => Ok(None),
    }
}

/// An `interval` parameter: another kind silently gives `None`; null is fatal.
pub fn interval_param(args: &[Value], i: usize) -> Result<Option<Rc<Interval>>, RuntimeError> {
    match arg(args, i) {
        Value::Interval(iv) => Ok(Some(iv)),
        Value::Null => Err(null_deref("Interval")),
        _ => Ok(None),
    }
}

/// A new empty array value (default results).
pub fn empty_array(h: &mut dyn Host) -> Result<Value, RuntimeError> {
    if !h.ctx().v(4) {
        return crate::legacy::empty(h.ctx());
    }
    let ram = h.ctx().ram.clone();
    Ok(Value::Array(Array::new(&ram)?))
}

/// `C(1 + trunc(5 · n · ln n))` (sorting cost; `n = 0 → 1`).
pub fn sort_cost(n: usize) -> i64 {
    if n == 0 {
        return 1;
    }
    let nf = n as f64;
    1 + (5.0 * nf * crate::jmath::log(nf)) as i64
}
