//! Runtime errors and the AI log.
//!
//! Spec: semantics §8 and stdlib §1.12. A *fatal* error ends the current execution (turn) and
//! is returned as `Err(RuntimeError)` by every runtime helper. A *logged* error does not stop
//! the program: it is appended to the [`Log`] (after a checked charge of 10 000 operations, see
//! `log_error`) and the faulty operation yields its documented fallback value.

use std::fmt;

/// Official runtime error codes (names and ordinals of the reference `Error` enumeration).
///
/// Only the codes the runtime (and the interpreter built on it) can raise or log are listed;
/// the ordinals are those quoted by the specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    /// v1 division by zero (logged).
    DivisionByZero,
    /// Calling a value that is not a function (logged).
    CanNotExecuteValue,
    /// Java exception escaping user code: arithmetic by zero, sort contract violation (fatal).
    AiInterrupted,
    /// Unknown method (logged).
    UnknownMethod,
    /// Unknown static method (logged).
    UnknownStaticMethod,
    /// A user `string()` method did not return a string (logged).
    StringMethodMustReturnString,
    /// Unknown field (logged, or fatal for compound assignments).
    UnknownField,
    /// Unknown constructor arity (logged).
    UnknownConstructor,
    /// `instanceof` with a non-class right operand (logged).
    InstanceofMustBeClass,
    /// `foreach` over a non-iterable value (logged).
    NotIterable,
    /// Stack exhaustion (fatal).
    Stackoverflow,
    /// Invalid operator use, e.g. `++` on a boxed non-number (logged).
    InvalidOperator,
    /// Private field access (logged).
    PrivateField,
    /// Protected field access (logged).
    ProtectedField,
    /// Private static field access (logged).
    PrivateStaticField,
    /// Protected static field access (logged).
    ProtectedStaticField,
    /// Private method call (logged).
    PrivateMethod,
    /// Protected method call (logged).
    ProtectedMethod,
    /// Private static method call (logged).
    PrivateStaticMethod,
    /// Protected static method call (logged).
    ProtectedStaticMethod,
    /// Indexing or slicing a non-container (logged).
    ValueIsNotAnArray,
    /// Array index out of range (logged; fatal in strict mode writes).
    ArrayOutOfBound,
    /// Wrong argument type for a typed parameter (logged).
    WrongArgumentType,
    /// Unmapped host exception (fatal).
    UnknownError,
    /// Operation budget exhausted (fatal).
    TooMuchOperations,
    /// RAM budget exhausted, string or big integer too large (fatal).
    OutOfMemory,
    /// Assignment to a final field (logged, or fatal for static compound assignments).
    CannotAssignFinalField,
    /// Map or set structurally modified during its own iteration (fatal).
    ModificationDuringIteration,
    /// Failed typed conversion or cast (fatal).
    ImpossibleCast,
    /// `as` mismatch on a typed container (logged before the fatal cast).
    ImpossibleCastValues,
    /// `in` on a non-container (logged).
    OperatorInOnInvalidContainer,
    /// Iterating or slicing an unbounded interval (logged).
    CannotIterateUnboundedInterval,
    /// Closed infinite interval bound (fatal).
    IntervalInfiniteClosed,
    /// v5 strict mode: missing map key (fatal).
    MapKeyNotFound,
}

impl ErrorCode {
    /// The official ordinal (`errorCode` in the AI log).
    pub fn ordinal(self) -> u32 {
        match self {
            ErrorCode::DivisionByZero => 57,
            ErrorCode::CanNotExecuteValue => 58,
            ErrorCode::AiInterrupted => 64,
            ErrorCode::UnknownMethod => 69,
            ErrorCode::UnknownStaticMethod => 70,
            ErrorCode::StringMethodMustReturnString => 71,
            ErrorCode::UnknownField => 72,
            ErrorCode::UnknownConstructor => 73,
            ErrorCode::InstanceofMustBeClass => 74,
            ErrorCode::NotIterable => 75,
            ErrorCode::Stackoverflow => 76,
            ErrorCode::InvalidOperator => 77,
            ErrorCode::PrivateField => 78,
            ErrorCode::ProtectedField => 79,
            ErrorCode::PrivateStaticField => 80,
            ErrorCode::ProtectedStaticField => 81,
            ErrorCode::PrivateMethod => 82,
            ErrorCode::ProtectedMethod => 83,
            ErrorCode::PrivateStaticMethod => 86,
            ErrorCode::ProtectedStaticMethod => 87,
            ErrorCode::ValueIsNotAnArray => 92,
            ErrorCode::ArrayOutOfBound => 96,
            ErrorCode::WrongArgumentType => 98,
            ErrorCode::UnknownError => 99,
            ErrorCode::TooMuchOperations => 101,
            ErrorCode::OutOfMemory => 103,
            ErrorCode::CannotAssignFinalField => 107,
            ErrorCode::ModificationDuringIteration => 111,
            ErrorCode::ImpossibleCast => 122,
            ErrorCode::ImpossibleCastValues => 130,
            ErrorCode::OperatorInOnInvalidContainer => 139,
            ErrorCode::CannotIterateUnboundedInterval => 140,
            ErrorCode::IntervalInfiniteClosed => 142,
            ErrorCode::MapKeyNotFound => 182,
        }
    }

    /// The official name (as in the reference enumeration).
    pub fn name(self) -> &'static str {
        match self {
            ErrorCode::DivisionByZero => "DIVISION_BY_ZERO",
            ErrorCode::CanNotExecuteValue => "CAN_NOT_EXECUTE_VALUE",
            ErrorCode::AiInterrupted => "AI_INTERRUPTED",
            ErrorCode::UnknownMethod => "UNKNOWN_METHOD",
            ErrorCode::UnknownStaticMethod => "UNKNOWN_STATIC_METHOD",
            ErrorCode::StringMethodMustReturnString => "STRING_METHOD_MUST_RETURN_STRING",
            ErrorCode::UnknownField => "UNKNOWN_FIELD",
            ErrorCode::UnknownConstructor => "UNKNOWN_CONSTRUCTOR",
            ErrorCode::InstanceofMustBeClass => "INSTANCEOF_MUST_BE_CLASS",
            ErrorCode::NotIterable => "NOT_ITERABLE",
            ErrorCode::Stackoverflow => "STACKOVERFLOW",
            ErrorCode::InvalidOperator => "INVALID_OPERATOR",
            ErrorCode::PrivateField => "PRIVATE_FIELD",
            ErrorCode::ProtectedField => "PROTECTED_FIELD",
            ErrorCode::PrivateStaticField => "PRIVATE_STATIC_FIELD",
            ErrorCode::ProtectedStaticField => "PROTECTED_STATIC_FIELD",
            ErrorCode::PrivateMethod => "PRIVATE_METHOD",
            ErrorCode::ProtectedMethod => "PROTECTED_METHOD",
            ErrorCode::PrivateStaticMethod => "PRIVATE_STATIC_METHOD",
            ErrorCode::ProtectedStaticMethod => "PROTECTED_STATIC_METHOD",
            ErrorCode::ValueIsNotAnArray => "VALUE_IS_NOT_AN_ARRAY",
            ErrorCode::ArrayOutOfBound => "ARRAY_OUT_OF_BOUND",
            ErrorCode::WrongArgumentType => "WRONG_ARGUMENT_TYPE",
            ErrorCode::UnknownError => "UNKNOWN_ERROR",
            ErrorCode::TooMuchOperations => "TOO_MUCH_OPERATIONS",
            ErrorCode::OutOfMemory => "OUT_OF_MEMORY",
            ErrorCode::CannotAssignFinalField => "CANNOT_ASSIGN_FINAL_FIELD",
            ErrorCode::ModificationDuringIteration => "MODIFICATION_DURING_ITERATION",
            ErrorCode::ImpossibleCast => "IMPOSSIBLE_CAST",
            ErrorCode::ImpossibleCastValues => "IMPOSSIBLE_CAST_VALUES",
            ErrorCode::OperatorInOnInvalidContainer => "OPERATOR_IN_ON_INVALID_CONTAINER",
            ErrorCode::CannotIterateUnboundedInterval => "CANNOT_ITERATE_UNBOUNDED_INTERVAL",
            ErrorCode::IntervalInfiniteClosed => "INTERVAL_INFINITE_CLOSED",
            ErrorCode::MapKeyNotFound => "MAP_KEY_NOT_FOUND",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A fatal runtime error: it ends the current execution (turn).
///
/// `params` are the error parameters already rendered to text (internal `string` rendering).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeError {
    /// The official error code.
    pub code: ErrorCode,
    /// Rendered parameters (may be empty).
    pub params: Vec<String>,
    /// A console warning line the host must log before reporting the error (e.g. the
    /// `[RAM error] RAM used: N` line that precedes `OUT_OF_MEMORY`).
    pub warning: Option<String>,
    /// The reference raises this error as a Java exception (a failed cast, a null
    /// dereference) rather than as a LeekScript error: a method called through a receiver
    /// of unknown type logs it and returns null instead of stopping (semantics §6.5).
    pub host_exception: bool,
}

impl RuntimeError {
    /// A fatal error without parameters.
    pub fn new(code: ErrorCode) -> Self {
        RuntimeError {
            code,
            params: Vec::new(),
            warning: None,
            host_exception: false,
        }
    }

    /// A fatal error with parameters.
    pub fn with_params(code: ErrorCode, params: Vec<String>) -> Self {
        RuntimeError {
            code,
            params,
            warning: None,
            host_exception: false,
        }
    }

    /// [`RuntimeError::with_params`] for an error the reference raises as a Java exception
    /// ([`RuntimeError::host_exception`]).
    pub fn host(code: ErrorCode, params: Vec<String>) -> Self {
        RuntimeError {
            host_exception: true,
            ..RuntimeError::with_params(code, params)
        }
    }

    /// `AI_INTERRUPTED` carrying a Java exception message (e.g. `Negative exponent`).
    pub fn interrupted(message: &str) -> Self {
        RuntimeError::with_params(ErrorCode::AiInterrupted, vec![message.to_string()])
    }

    /// `DIVISION_BY_ZERO`: an integer or big-integer division or remainder by zero (the
    /// reference maps Java's arithmetic "by zero" exceptions to it, without parameters).
    pub fn division_by_zero() -> Self {
        RuntimeError::new(ErrorCode::DivisionByZero)
    }

    /// `TOO_MUCH_OPERATIONS`.
    pub fn too_much_operations() -> Self {
        RuntimeError::new(ErrorCode::TooMuchOperations)
    }

    /// `OUT_OF_MEMORY` preceded by a console warning line.
    pub fn out_of_memory(warning: Option<String>) -> Self {
        RuntimeError {
            code: ErrorCode::OutOfMemory,
            params: Vec::new(),
            warning,
            host_exception: false,
        }
    }

    /// Whether the error is an out-of-budget error (operations or memory).
    pub fn is_budget(&self) -> bool {
        matches!(
            self.code,
            ErrorCode::TooMuchOperations | ErrorCode::OutOfMemory
        )
    }
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.code)?;
        if !self.params.is_empty() {
            write!(f, "({})", self.params.join(", "))?;
        }
        Ok(())
    }
}

impl std::error::Error for RuntimeError {}

/// Severity of a console line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    /// Standard line (`debug`).
    Standard,
    /// Warning line (`debugW`).
    Warning,
    /// Error line (`debugE`, failed asserts, JSON failures).
    Error,
}

/// One entry of the AI log.
#[derive(Debug, Clone, PartialEq)]
pub enum LogEntry {
    /// A console line written by the program or by a library function.
    Console {
        /// Severity.
        level: LogLevel,
        /// The text (UTF-16 lossily converted).
        text: String,
        /// Explicit colour (`debugC`), 32-bit.
        color: Option<i32>,
    },
    /// A system (runtime) error or warning with an official code.
    System {
        /// `true` for an error (type 8 in the log), `false` for a warning (type 7).
        error: bool,
        /// The official code.
        code: ErrorCode,
        /// Parameters rendered with the internal `string` conversion.
        params: Vec<String>,
        /// Stack trace supplied by the host (`\t▶ AI <file>, line <n>\n` lines).
        trace: String,
    },
}

/// Size budget of the AI log, in characters (semantics §8.1.3).
pub const LOG_CHAR_BUDGET: usize = 500_000;

/// The AI log: console lines and logged system errors.
#[derive(Debug, Clone, Default)]
pub struct Log {
    /// Entries in order.
    pub entries: Vec<LogEntry>,
    /// Characters accounted so far against [`LOG_CHAR_BUDGET`].
    pub chars: usize,
}

impl Log {
    /// Appends an entry unless the character budget is exhausted (then it is silently dropped).
    ///
    // Spec §8.1.3: "the log has a 500 000-character budget; once exhausted entries are silently
    // dropped". The unit counted is not detailed: we count the console text length, and for
    // system entries the parameters plus the trace.
    pub fn push(&mut self, entry: LogEntry) {
        let size = match &entry {
            LogEntry::Console { text, .. } => text.chars().count(),
            LogEntry::System { params, trace, .. } => {
                params.iter().map(|p| p.chars().count()).sum::<usize>() + trace.chars().count()
            }
        };
        if self.chars >= LOG_CHAR_BUDGET {
            return;
        }
        self.chars += size;
        self.entries.push(entry);
    }

    /// Number of system error entries logged so far.
    pub fn system_errors(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| matches!(e, LogEntry::System { error: true, .. }))
            .count()
    }
}
