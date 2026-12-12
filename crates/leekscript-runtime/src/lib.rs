//! LeekScript runtime (unofficial, clean-room): the value model, operators, conversions and
//! printing, containers and the non-fight standard library, for language versions 1 to 5.
//!
//! Source of truth: `docs/spec/semantics.md`, `docs/spec/stdlib.md` and
//! `docs/spec/operations.md` (§3 dynamic charges, §5 RAM); versions 1–3 as differences in
//! `docs/spec/legacy.md` (legacy arrays in [`legacy`], their library in
//! [`stdlib::legacy`]).
//!
//! # Overview
//!
//! * [`Value`] — every run-time value; containers are shared references.
//! * [`Ctx`] — per-AI state: version, strict flag, [`Ops`] counter, [`Ram`] accounting,
//!   [`JavaRandom`] generator, [`Log`], [`Clock`], built-in classes.
//! * [`Host`] — implemented by the interpreter so library code can call LeekScript functions
//!   (callbacks, comparators, user `string()` methods). [`Ctx`] implements it for contexts
//!   without user code.
//! * [`operators`] — every operator as a function; [`convert`] — implicit conversions;
//!   [`render`] — `string` / `export`; [`access`] — indexing, slices, iteration cursors.
//! * [`stdlib`] — the registry ([`stdlib::FUNCTIONS`], [`stdlib::lookup`]) and the native
//!   implementations.
//! * [`RuntimeError`] is a fatal error; logged errors go through [`ctx::log_error`].

pub mod access;
pub mod bigops;
pub mod budget;
pub mod convert;
pub mod ctx;
pub mod error;
pub mod jmath;
pub mod json;
pub mod legacy;
pub mod lstr;
pub mod numfmt;
pub mod operators;
pub mod random;
pub mod render;
pub mod stdlib;
pub mod timsort;
pub mod value;

pub use budget::{Ops, Ram};
pub use ctx::{
    BuiltinClasses, Clock, Ctx, EmptyFolder, FileRead, FileSource, Files, Host, Version, log_error,
    log_warning,
};
pub use error::{ErrorCode, Log, LogEntry, LogLevel, RuntimeError};
pub use legacy::LegacyArray;
pub use lstr::LStr;
pub use random::JavaRandom;
pub use value::{
    Array, BigValue, Bounds, BuiltinClass, ClassDef, FieldDecl, Function, FunctionName, Instance,
    Interval, Map, Object, ObjectField, Set, Value, Visibility,
};
