//! Per-AI runtime state ([`Ctx`]) and the interpreter interface ([`Host`]).

use std::collections::HashMap;
use std::rc::Rc;

use crate::budget::{Ops, Ram};
use crate::error::{ErrorCode, Log, LogEntry, LogLevel, RuntimeError};
use crate::random::JavaRandom;
use crate::value::{BuiltinClass, ClassDef, Value};

/// A LeekScript language version (1 to 5). Versions 1–3 use legacy arrays
/// ([`crate::legacy`]) and the legacy library implementations; version 1 also prints reals
/// in the fr_FR `DecimalFormat` form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(pub u8);

impl Version {
    /// Version 4 (default public version).
    pub const V4: Version = Version(4);
    /// Version 5 (gated).
    pub const V5: Version = Version(5);

    /// Whether the version is at least `n`.
    pub fn at_least(self, n: u8) -> bool {
        self.0 >= n
    }
}

/// The AI's clock (semantics §9.2): in a fight, the fight creation date. Injected by the host
/// so the library stays deterministic and WASM-clean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Clock {
    /// Unix time in milliseconds.
    pub timestamp_ms: i64,
    /// Offset of the host time zone from UTC, in seconds, at that instant.
    pub utc_offset_seconds: i32,
}

/// The built-in class values, created once per AI.
#[derive(Debug, Clone)]
pub struct BuiltinClasses {
    classes: HashMap<BuiltinClass, Rc<ClassDef>>,
}

impl Default for BuiltinClasses {
    fn default() -> Self {
        BuiltinClasses::new()
    }
}

impl BuiltinClasses {
    /// Builds the hierarchy of semantics §2.11.2.
    pub fn new() -> Self {
        let mut classes: HashMap<BuiltinClass, Rc<ClassDef>> = HashMap::new();
        // Parents before children.
        let order = [
            BuiltinClass::Value,
            BuiltinClass::Json,
            BuiltinClass::System,
            BuiltinClass::Math,
            BuiltinClass::Null,
            BuiltinClass::Boolean,
            BuiltinClass::Number,
            BuiltinClass::Real,
            BuiltinClass::Integer,
            BuiltinClass::BigInteger,
            BuiltinClass::Array,
            BuiltinClass::Map,
            BuiltinClass::Interval,
            BuiltinClass::Set,
            BuiltinClass::String,
            BuiltinClass::Object,
            BuiltinClass::Function,
            BuiltinClass::Class,
        ];
        for b in order {
            let parent = b.parent().map(|p| classes[&p].clone());
            let mut def = ClassDef::user(b.name(), parent, Vec::new());
            def.builtin = Some(b);
            classes.insert(b, Rc::new(def));
        }
        BuiltinClasses { classes }
    }

    /// The class value of a built-in class.
    pub fn get(&self, b: BuiltinClass) -> Rc<ClassDef> {
        self.classes[&b].clone()
    }

    /// `classOf(v)` / `v.class` (semantics §2.11.1).
    pub fn class_of(&self, v: &Value) -> Rc<ClassDef> {
        let b = match v {
            Value::Null => BuiltinClass::Null,
            Value::Bool(_) => BuiltinClass::Boolean,
            Value::Int(_) => BuiltinClass::Integer,
            Value::Real(_) => BuiltinClass::Real,
            Value::Big(_) => BuiltinClass::BigInteger,
            Value::Str(_) => BuiltinClass::String,
            Value::Array(_) | Value::Legacy(_) => BuiltinClass::Array,
            Value::Map(_) => BuiltinClass::Map,
            Value::Set(_) => BuiltinClass::Set,
            Value::Interval(_) => BuiltinClass::Interval,
            Value::Object(_) => BuiltinClass::Object,
            Value::Function(_) => BuiltinClass::Function,
            Value::Class(_) => BuiltinClass::Class,
            Value::Instance(i) => return i.class.clone(),
        };
        self.get(b)
    }
}

/// The files a program reads at run time (`fileRead` with a computed path; host functions
/// with a file argument), provided by the host.
pub trait FileSource {
    /// The normalised name of `path` seen from the file named `from`: relative to its folder,
    /// or from the owner's root when `path` starts with `/` (a file is looked up and counted
    /// once whatever path names it).
    fn resolve(&self, from: &str, path: &str) -> String;

    /// The text of the file `name` (a [`Self::resolve`] result) among the owner's files;
    /// `None` when there is no such file.
    fn read(&self, name: &str) -> Option<String>;
}

/// A folder without files (snippets: a computed path is never found).
#[derive(Debug, Clone, Copy, Default)]
pub struct EmptyFolder;

impl FileSource for EmptyFolder {
    fn resolve(&self, _from: &str, path: &str) -> String {
        path.to_string()
    }

    fn read(&self, _name: &str) -> Option<String> {
        None
    }
}

/// The outcome of a run-time file read ([`Files::read`]).
#[derive(Debug, Clone, PartialEq)]
pub enum FileRead {
    /// The file's text.
    Found(Rc<str>),
    /// No such file (`FILE_NOT_FOUND`, logged once per path).
    NotFound,
    /// Over 64 KB, or over the 256 KB read in all (`FILE_TOO_LARGE`, logged once per path).
    TooLarge,
    /// Past the 100 different paths of a fight (one console warning in all).
    Refused,
    /// A failure already reported for this path, or no file source (code compiled without a
    /// folder).
    Silent,
}

/// Maximum size of one file read at run time (characters).
pub const FILE_MAX_SIZE: usize = 64 * 1024;
/// Maximum size of all the files read at run time (characters).
pub const FILES_MAX_TOTAL: usize = 256 * 1024;
/// Maximum number of different paths read at run time.
pub const FILES_MAX_PATHS: usize = 100;
/// Operations of looking a new path up.
pub const FILE_LOOKUP_OPERATIONS: i64 = 1000;

/// Run-time file reads: the host's [`FileSource`], the paths already looked up and the
/// budgets (oracle bcc97d9).
#[derive(Clone, Default)]
pub struct Files {
    /// The host's files (none: code compiled without a folder).
    pub source: Option<Rc<dyn FileSource>>,
    seen: HashMap<String, Option<Rc<str>>>,
    total: usize,
    refused: bool,
}

impl std::fmt::Debug for Files {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Files")
            .field("source", &self.source.is_some())
            .field("paths", &self.seen.len())
            .field("total", &self.total)
            .finish()
    }
}

impl Files {
    /// Files read through `source`.
    pub fn new(source: Rc<dyn FileSource>) -> Self {
        Files {
            source: Some(source),
            ..Files::default()
        }
    }

    /// Looks `path` up from the file `from`; `charge` receives the operations of a new path:
    /// the lookup, then the text's length when found (a later read of it is free).
    pub fn read(
        &mut self,
        from: &str,
        path: &str,
        charge: &mut dyn FnMut(i64) -> Result<(), RuntimeError>,
    ) -> Result<FileRead, RuntimeError> {
        let Some(source) = self.source.clone() else {
            return Ok(FileRead::Silent);
        };
        let key = source.resolve(from, path);
        if let Some(found) = self.seen.get(&key) {
            return Ok(found.clone().map_or(FileRead::Silent, FileRead::Found));
        }
        if self.seen.len() >= FILES_MAX_PATHS {
            if self.refused {
                return Ok(FileRead::Silent);
            }
            self.refused = true;
            return Ok(FileRead::Refused);
        }
        charge(FILE_LOOKUP_OPERATIONS)?;
        let text = source.read(&key);
        let (result, kept) = match text {
            None => (FileRead::NotFound, None),
            Some(t) => {
                let n = t.chars().count();
                if n > FILE_MAX_SIZE || self.total + n > FILES_MAX_TOTAL {
                    (FileRead::TooLarge, None)
                } else {
                    // The text costs its length once, at its first read.
                    charge(n as i64)?;
                    self.total += n;
                    let t: Rc<str> = Rc::from(t);
                    (FileRead::Found(t.clone()), Some(t))
                }
            }
        };
        self.seen.insert(key, kept);
        Ok(result)
    }
}

/// Per-AI runtime state shared by every helper: version, strictness, operation counter, RAM,
/// random generator, log, clock and built-in classes.
#[derive(Debug, Clone)]
pub struct Ctx {
    /// Language version of the running file.
    pub version: Version,
    /// Strict mode of the running file.
    pub strict: bool,
    /// Operation counter.
    pub ops: Ops,
    /// RAM accounting handle.
    pub ram: Ram,
    /// The AI's random generator (seeded by the host).
    pub rng: JavaRandom,
    /// The AI log.
    pub log: Log,
    /// The AI's clock.
    pub clock: Clock,
    /// Built-in class values.
    pub classes: BuiltinClasses,
    /// Files read at run time.
    pub files: Files,
}

impl Ctx {
    /// A context with default budgets (20 000 000 operations, 12 500 000 RAM units), a
    /// generator seeded with 0 and the Unix epoch as clock.
    pub fn new(version: Version) -> Self {
        let ops = Ops::default();
        let ram = Ram::default();
        ram.link_ops(&ops);
        Ctx {
            version,
            strict: false,
            ops,
            ram,
            rng: JavaRandom::new(0),
            log: Log::default(),
            clock: Clock::default(),
            classes: BuiltinClasses::new(),
            // No files unless the host provides them (a computed path is not found).
            files: Files::new(Rc::new(EmptyFolder)),
        }
    }

    /// Checked charge `C(n)`.
    pub fn charge(&mut self, n: i64) -> Result<(), RuntimeError> {
        self.ops.charge(n)
    }

    /// Unchecked charge `U(n)`.
    pub fn charge_unchecked(&mut self, n: i64) {
        self.ops.charge_unchecked(n)
    }

    /// Whether the version is at least `n`.
    pub fn v(&self, n: u8) -> bool {
        self.version.at_least(n)
    }
}

/// The interface the interpreter implements so that library code can call back into
/// LeekScript code. [`Ctx`] itself implements it for contexts without user code (system
/// function values are still callable).
pub trait Host {
    /// The per-AI state.
    fn ctx(&mut self) -> &mut Ctx;

    /// Calls a function value (user function, lambda, bound method, system function, class
    /// value) with positional arguments, paying its entry charges (operations §3.13).
    /// Missing parameters get their defaults; extra arguments are ignored (stdlib §1.7).
    fn call(&mut self, f: &Value, args: &[Value]) -> Result<Value, RuntimeError>;

    /// The declared parameter count of a function value (legacy callbacks dispatch on it);
    /// `None` when unknown.
    fn param_count(&mut self, f: &Value) -> Option<usize> {
        if let Value::Function(func) = f
            && let crate::value::FunctionName::System(name) = func.name
        {
            return crate::stdlib::FUNCTIONS
                .iter()
                .find(|d| d.name == name)
                .map(|d| d.max_args);
        }
        None
    }

    /// v1: calls `f` with `args` where `args[index]` is passed as a cell: the element `key`
    /// of `array` when given (an `@` parameter aliases the element), else a fresh cell
    /// (a plain parameter copies it, an `@` parameter takes it for free).
    fn call_element(
        &mut self,
        f: &Value,
        args: &[Value],
        index: usize,
        element: Option<(&std::rc::Rc<crate::legacy::LegacyArray>, &Value)>,
    ) -> Result<Value, RuntimeError> {
        let _ = (index, element);
        self.call(f, args)
    }

    /// v1: whether the last user function call returned a cell (legacy spec §4.4).
    fn returned_cell(&mut self) -> bool {
        false
    }

    /// Calls the 0-argument `string()` method of a class instance if its class (or an
    /// ancestor) declares one; `Ok(None)` otherwise (semantics §5.4).
    fn call_string_method(&mut self, _instance: &Value) -> Result<Option<Value>, RuntimeError> {
        Ok(None)
    }

    /// The current LeekScript stack trace for logged errors (`\t▶ AI <file>, line <n>\n` per
    /// frame, innermost first).
    fn trace(&mut self) -> String {
        String::new()
    }

    /// The calling LeekScript position `(line, file)`, for `getSourceLine` / `getSourceFile`
    /// called through a function value.
    fn source_position(&mut self) -> Option<(i64, String)> {
        None
    }
}

impl Host for Ctx {
    fn ctx(&mut self) -> &mut Ctx {
        self
    }

    fn call(&mut self, f: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
        if let Value::Function(func) = f
            && let crate::value::FunctionName::System(name) = func.name
        {
            return crate::stdlib::call_value(self, name, args);
        }
        log_error(self, ErrorCode::CanNotExecuteValue, std::slice::from_ref(f))?;
        Ok(Value::Null)
    }
}

/// Logs a system error (semantics §8.1): charges `C(10 000)` first (an overflow there prevents
/// the log), then renders the parameters with the internal `string` conversion (which may run
/// user code and costs operations) and appends the entry.
pub fn log_error(h: &mut dyn Host, code: ErrorCode, params: &[Value]) -> Result<(), RuntimeError> {
    log_system(h, true, code, params)
}

/// Logs a system warning (same costs as [`log_error`]).
pub fn log_warning(
    h: &mut dyn Host,
    code: ErrorCode,
    params: &[Value],
) -> Result<(), RuntimeError> {
    log_system(h, false, code, params)
}

fn log_system(
    h: &mut dyn Host,
    error: bool,
    code: ErrorCode,
    params: &[Value],
) -> Result<(), RuntimeError> {
    h.ctx().charge(10_000)?;
    let mut rendered = Vec::with_capacity(params.len());
    for p in params {
        rendered.push(crate::render::to_lstr(h, p)?.to_string_lossy());
    }
    let trace = h.trace();
    h.ctx().log.push(LogEntry::System {
        error,
        code,
        params: rendered,
        trace,
    });
    Ok(())
}

/// Appends a console line (no charge; callers charge per their own rules).
pub fn log_console(ctx: &mut Ctx, level: LogLevel, text: String, color: Option<i32>) {
    ctx.log.push(LogEntry::Console { level, text, color });
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder;

    impl FileSource for Folder {
        fn resolve(&self, _from: &str, path: &str) -> String {
            path.trim_start_matches("./").to_string()
        }

        fn read(&self, name: &str) -> Option<String> {
            match name {
                "a.txt" => Some("abc".into()),
                "big.txt" => Some("x".repeat(FILE_MAX_SIZE + 1)),
                _ => None,
            }
        }
    }

    fn read(files: &mut Files, path: &str) -> (FileRead, i64) {
        let mut charged = 0;
        let r = files
            .read("m.leek", path, &mut |n| {
                charged += n;
                Ok(())
            })
            .unwrap();
        (r, charged)
    }

    #[test]
    fn file_reads_are_cached_and_capped() {
        let mut files = Files::new(Rc::new(Folder));
        assert_eq!(
            read(&mut files, "a.txt"),
            (FileRead::Found("abc".into()), 1003)
        );
        // Same file under another path: cached, free (its length included).
        assert_eq!(
            read(&mut files, "./a.txt"),
            (FileRead::Found("abc".into()), 0)
        );
        assert_eq!(read(&mut files, "b.txt"), (FileRead::NotFound, 1000));
        assert_eq!(read(&mut files, "b.txt"), (FileRead::Silent, 0));
        assert_eq!(read(&mut files, "big.txt"), (FileRead::TooLarge, 1000));
        for i in 0..97 {
            read(&mut files, &format!("f{i}"));
        }
        assert_eq!(read(&mut files, "g"), (FileRead::Refused, 0));
        assert_eq!(read(&mut files, "h"), (FileRead::Silent, 0));
        assert_eq!(
            read(&mut files, "a.txt"),
            (FileRead::Found("abc".into()), 0)
        );
        // No source: nothing read, nothing reported.
        assert_eq!(read(&mut Files::default(), "a.txt"), (FileRead::Silent, 0));
    }
}
