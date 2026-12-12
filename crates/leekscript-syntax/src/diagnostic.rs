//! Diagnostics: the official error codes, severities and the [`Diagnostic`] record.

use crate::span::Span;

/// Severity of a [`Diagnostic`] (the reference serialises `0 = error`, `1 = warning`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Severity {
    /// Blocks compilation.
    Error,
    /// Informational; never blocks compilation.
    Warning,
}

/// A diagnostic produced while lexing / parsing (or, by other crates, while analysing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// Official error code.
    pub code: ErrorCode,
    /// Error or warning.
    pub severity: Severity,
    /// Byte range the diagnostic points at (may be empty for "zero-width" locations).
    pub span: Span,
    /// Message parameters, in the reference's order.
    pub params: Vec<String>,
}

impl Diagnostic {
    /// Creates an error diagnostic without parameters.
    pub fn error(code: ErrorCode, span: Span) -> Self {
        Self {
            code,
            severity: Severity::Error,
            span,
            params: Vec::new(),
        }
    }

    /// Creates a warning diagnostic without parameters.
    pub fn warning(code: ErrorCode, span: Span) -> Self {
        Self {
            code,
            severity: Severity::Warning,
            span,
            params: Vec::new(),
        }
    }

    /// Returns the diagnostic with the given parameters.
    pub fn with_params(mut self, params: Vec<String>) -> Self {
        self.params = params;
        self
    }

    /// `true` for [`Severity::Error`].
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}

/// The official LeekScript error codes (names of the reference's `Error` enumeration).
///
/// The enumeration covers every code named by the specification (lexer, parser, analysis and
/// run-time codes); [`ErrorCode::name`] gives the official SCREAMING_CASE spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ErrorCode {
    /// `AI_INTERRUPTED`.
    AiInterrupted,
    /// `AI_NAME_EXPECTED`.
    AiNameExpected,
    /// `AI_NOT_EXISTING`.
    AiNotExisting,
    /// `AI_TIMEOUT`.
    AiTimeout,
    /// `AMBIGUOUS_OVERLOAD`.
    AmbiguousOverload,
    /// `ANNOTATION_ARGUMENT_INVALID`.
    AnnotationArgumentInvalid,
    /// `ANNOTATION_DEPRECATED_CALL`.
    AnnotationDeprecatedCall,
    /// `ANNOTATION_INVALID_CONTEXT`.
    AnnotationInvalidContext,
    /// `ANNOTATION_NODISCARD`.
    AnnotationNodiscard,
    /// `ANNOTATION_NOT_PURE`: a `@pure` function has a side effect (warning).
    AnnotationNotPure,
    /// `ANNOTATION_OVERRIDE_NO_PARENT`.
    AnnotationOverrideNoParent,
    /// `ANNOTATION_TAILREC_NOT_TAIL`.
    AnnotationTailrecNotTail,
    /// `ANNOTATION_TODO`.
    AnnotationTodo,
    /// `ANNOTATION_UNKNOWN`.
    AnnotationUnknown,
    /// `ARRAY_OUT_OF_BOUND`.
    ArrayOutOfBound,
    /// `ARROW_EXPECTED`.
    ArrowExpected,
    /// `ASSIGN_SAME_VARIABLE`.
    AssignSameVariable,
    /// `ASSIGNMENT_INCOMPATIBLE_TYPE`.
    AssignmentIncompatibleType,
    /// `ASSOCIATIVE_ARRAY`.
    AssociativeArray,
    /// `BREAK_OUT_OF_LOOP`.
    BreakOutOfLoop,
    /// `CAN_NOT_EXECUTE_VALUE`.
    CanNotExecuteValue,
    /// `CANNOT_ASSIGN_FINAL_FIELD`.
    CannotAssignFinalField,
    /// `CANNOT_ASSIGN_FINAL_VALUE`.
    CannotAssignFinalValue,
    /// `CANNOT_ITERATE_UNBOUNDED_INTERVAL`.
    CannotIterateUnboundedInterval,
    /// `CANNOT_REDEFINE_FUNCTION`.
    CannotRedefineFunction,
    /// `CANT_ADD_INSTRUCTION_AFTER_BREAK`.
    CantAddInstructionAfterBreak,
    /// `CANT_ASSIGN_VALUE`.
    CantAssignValue,
    /// `CASE_OR_DEFAULT_EXPECTED`.
    CaseOrDefaultExpected,
    /// `CLASS_MEMBER_DOES_NOT_EXIST`.
    ClassMemberDoesNotExist,
    /// `CLASS_STATIC_MEMBER_DOES_NOT_EXIST`.
    ClassStaticMemberDoesNotExist,
    /// `CLOSING_CHEVRON_EXPECTED`.
    ClosingChevronExpected,
    /// `CLOSING_PARENTHESIS_EXPECTED`.
    ClosingParenthesisExpected,
    /// `CLOSING_SQUARE_BRACKET_EXPECTED`.
    ClosingSquareBracketExpected,
    /// `CODE_TOO_LARGE`.
    CodeTooLarge,
    /// `COLON_EXPECTED_AFTER_CASE`.
    ColonExpectedAfterCase,
    /// `COMMA_EXPECTED`.
    CommaExpected,
    /// `COMPARISON_ALWAYS_FALSE`.
    ComparisonAlwaysFalse,
    /// `COMPARISON_ALWAYS_TRUE`.
    ComparisonAlwaysTrue,
    /// `COMPILE_JAVA`: the reference's generated Java does not compile (v1–3 `arrayToSet`).
    CompileJava,
    /// `CONSTRUCTOR_ALREADY_EXISTS`.
    ConstructorAlreadyExists,
    /// `CONTINUE_OUT_OF_LOOP`.
    ContinueOutOfLoop,
    /// `DANGEROUS_CONVERSION`.
    DangerousConversion,
    /// `DANGEROUS_CONVERSION_VARIABLE`.
    DangerousConversionVariable,
    /// `DEFAULT_ARGUMENT_NOT_END`.
    DefaultArgumentNotEnd,
    /// `DIVISION_BY_ZERO`.
    DivisionByZero,
    /// `DOT_DOT_EXPECTED`.
    DotDotExpected,
    /// `DUPLICATED_ARGUMENT`.
    DuplicatedArgument,
    /// `DUPLICATED_CONSTRUCTOR`.
    DuplicatedConstructor,
    /// `DUPLICATED_METHOD`.
    DuplicatedMethod,
    /// `END_OF_CLASS_EXPECTED`.
    EndOfClassExpected,
    /// `END_OF_INSTRUCTION_EXPECTED`.
    EndOfInstructionExpected,
    /// `END_OF_SCRIPT_UNEXPECTED`.
    EndOfScriptUnexpected,
    /// `ENUM_DUPLICATE_VALUE`: two constants of a v5 enum have the same value (v5).
    EnumDuplicateValue,
    /// `ENUM_INVALID_VALUE`: a v5 enum value that is not an integer or string literal (v5).
    EnumInvalidValue,
    /// `ENUM_MIXED_VALUES`: integer and string values mixed in a v5 enum (v5).
    EnumMixedValues,
    /// `ENUM_NOT_EXHAUSTIVE`: a `match` / `switch` over a v5 enum forgets constants (v5).
    EnumNotExhaustive,
    /// `ENUM_RESTRICTED`: a field, constructor, `new` or `extends` on a v5 enum (v5).
    EnumRestricted,
    /// `ENUM_TYPE_MISMATCH`: a v5 enum mixed with its base type or another enum (v5).
    EnumTypeMismatch,
    /// `ENUM_UNKNOWN_VALUE`: a method of a v5 enum called on a value that is no constant (v5).
    EnumUnknownValue,
    /// `EXTENDS_LOOP`.
    ExtendsLoop,
    /// `FIELD_ALREADY_EXISTS`.
    FieldAlreadyExists,
    /// `FIELD_MAY_NOT_EXIST`.
    FieldMayNotExist,
    /// `FILE_NOT_FOUND`.
    FileNotFound,
    /// `FILE_PATH_EXPECTED`.
    FilePathExpected,
    /// `FILE_TOO_LARGE`.
    FileTooLarge,
    /// `FUNCTION_NAME_EXPECTED`.
    FunctionNameExpected,
    /// `FUNCTION_NAME_UNAVAILABLE`.
    FunctionNameUnavailable,
    /// `FUNCTION_NOT_AVAILABLE`.
    FunctionNotAvailable,
    /// `FUNCTION_ONLY_IN_MAIN_BLOCK`.
    FunctionOnlyInMainBlock,
    /// `GLOBAL_ONLY_IN_MAIN_BLOCK`.
    GlobalOnlyInMainBlock,
    /// `IMPOSSIBLE_CAST`.
    ImpossibleCast,
    /// `IMPOSSIBLE_CAST_VALUES`.
    ImpossibleCastValues,
    /// `INCLUDE_ONLY_IN_MAIN_BLOCK`.
    IncludeOnlyInMainBlock,
    /// `INCLUDE_REMOVED_IN_V5`.
    IncludeRemovedInV5,
    /// `INCOMPATIBLE_TYPE`.
    IncompatibleType,
    /// `INSTANCEOF_MUST_BE_CLASS`.
    InstanceofMustBeClass,
    /// `INTERVAL_INFINITE_CLOSED`.
    IntervalInfiniteClosed,
    /// `INVALID_CHAR`.
    InvalidChar,
    /// `INVALID_NUMBER`.
    InvalidNumber,
    /// `INVALID_OPERATOR`.
    InvalidOperator,
    /// `INVALID_PARAMETER_COUNT`.
    InvalidParameterCount,
    /// `KEYWORD_IN_EXPECTED`.
    KeywordInExpected,
    /// `KEYWORD_MUST_BE_IN_CLASS`.
    KeywordMustBeInClass,
    /// `KEYWORD_UNEXPECTED`.
    KeywordUnexpected,
    /// `MAP_DUPLICATED_KEY`.
    MapDuplicatedKey,
    /// `MAP_KEY_NOT_FOUND`.
    MapKeyNotFound,
    /// `MAY_NOT_BE_CALLABLE`.
    MayNotBeCallable,
    /// `MAY_NOT_BE_INDEXABLE`.
    MayNotBeIndexable,
    /// `MAY_NOT_BE_ITERABLE`.
    MayNotBeIterable,
    /// `MODIFICATION_DURING_ITERATION`.
    ModificationDuringIteration,
    /// `MODULE_VERSION_MISMATCH`.
    ModuleVersionMismatch,
    /// `MULTIPLE_NUMERIC_SEPARATORS`.
    MultipleNumericSeparators,
    /// `NO_BLOC_TO_CLOSE`.
    NoBlocToClose,
    /// `NO_IF_BLOCK`.
    NoIfBlock,
    /// `NONE`.
    None,
    /// `NOT_CALLABLE`.
    NotCallable,
    /// `NOT_INDEXABLE`.
    NotIndexable,
    /// `NOT_ITERABLE`.
    NotIterable,
    /// `OPEN_BLOC_REMAINING`.
    OpenBlocRemaining,
    /// `OPENING_CURLY_BRACKET_EXPECTED`.
    OpeningCurlyBracketExpected,
    /// `OPENING_PARENTHESIS_EXPECTED`.
    OpeningParenthesisExpected,
    /// `OPERATOR_IN_ON_INVALID_CONTAINER`.
    OperatorInOnInvalidContainer,
    /// `OPERATOR_UNEXPECTED`.
    OperatorUnexpected,
    /// `OUT_OF_MEMORY`.
    OutOfMemory,
    /// `OVERRIDDEN_METHOD_DIFFERENT_TYPE`.
    OverriddenMethodDifferentType,
    /// `OVERRIDDEN_METHOD_NARROWER_VISIBILITY`.
    OverriddenMethodNarrowerVisibility,
    /// `PACKAGE_HEADER_MISPLACED`.
    PackageHeaderMisplaced,
    /// `PARAMETER_NAME_EXPECTED`.
    ParameterNameExpected,
    /// `PARAMETER_NAME_UNAVAILABLE`.
    ParameterNameUnavailable,
    /// `PARENTHESIS_EXPECTED_AFTER_FUNCTION`.
    ParenthesisExpectedAfterFunction,
    /// `PARENTHESIS_EXPECTED_AFTER_PARAMETERS`.
    ParenthesisExpectedAfterParameters,
    /// `PRAGMA_DUPLICATE`.
    PragmaDuplicate,
    /// `PRAGMA_INVALID_VALUE`.
    PragmaInvalidValue,
    /// `PRAGMA_UNKNOWN`.
    PragmaUnknown,
    /// `PRIVATE_CONSTRUCTOR`.
    PrivateConstructor,
    /// `PRIVATE_FIELD`.
    PrivateField,
    /// `PRIVATE_METHOD`.
    PrivateMethod,
    /// `PRIVATE_STATIC_FIELD`.
    PrivateStaticField,
    /// `PRIVATE_STATIC_METHOD`.
    PrivateStaticMethod,
    /// `PROTECTED_CONSTRUCTOR`.
    ProtectedConstructor,
    /// `PROTECTED_FIELD`.
    ProtectedField,
    /// `PROTECTED_METHOD`.
    ProtectedMethod,
    /// `PROTECTED_STATIC_FIELD`.
    ProtectedStaticField,
    /// `PROTECTED_STATIC_METHOD`.
    ProtectedStaticMethod,
    /// `REFERENCE_DEPRECATED`.
    ReferenceDeprecated,
    /// `REMOVED_FUNCTION`.
    RemovedFunction,
    /// `REMOVED_FUNCTION_REPLACEMENT`.
    RemovedFunctionReplacement,
    /// `SIMPLE_ARRAY`.
    SimpleArray,
    /// `STACKOVERFLOW`.
    Stackoverflow,
    /// `STRING_METHOD_MUST_RETURN_STRING`.
    StringMethodMustReturnString,
    /// `STRING_NOT_CLOSED`.
    StringNotClosed,
    /// `SUPER_NOT_AVAILABLE_PARENT`.
    SuperNotAvailableParent,
    /// `SWITCH_DUPLICATE_DEFAULT`.
    SwitchDuplicateDefault,
    /// `SYMBOL_NOT_EXPORTED`.
    SymbolNotExported,
    /// `TEST_ANNOTATION_OUTSIDE_TEST_MODULE`.
    TestAnnotationOutsideTestModule,
    /// `TEST_DEPENDENCY_OUTSIDE_TESTS`.
    TestDependencyOutsideTests,
    /// `TEST_FUNCTION_WITH_PARAMETERS`.
    TestFunctionWithParameters,
    /// `TEST_MODULE_IMPORTED`.
    TestModuleImported,
    /// `THIS_NOT_ALLOWED_HERE`.
    ThisNotAllowedHere,
    /// `TOO_MUCH_ERRORS`.
    TooMuchErrors,
    /// `TOO_MUCH_OPERATIONS`.
    TooMuchOperations,
    /// `TRIPLE_EQUALS_DEPRECATED`.
    TripleEqualsDeprecated,
    /// `TYPE_EXPECTED`.
    TypeExpected,
    /// `TYPE_GUARD_PARAMETER_UNKNOWN`.
    TypeGuardParameterUnknown,
    /// `UNARY_OPERATOR_INCOMPATIBLE_TYPE`.
    UnaryOperatorIncompatibleType,
    /// `UNCOMPLETE_EXPRESSION`.
    UncompleteExpression,
    /// `UNKNOWN_CONSTRUCTOR`.
    UnknownConstructor,
    /// `UNKNOWN_ERROR`.
    UnknownError,
    /// `UNKNOWN_FIELD`.
    UnknownField,
    /// `UNKNOWN_METHOD`.
    UnknownMethod,
    /// `UNKNOWN_OPERATOR`.
    UnknownOperator,
    /// `UNKNOWN_STATIC_METHOD`.
    UnknownStaticMethod,
    /// `UNKNOWN_VARIABLE_OR_FUNCTION`.
    UnknownVariableOrFunction,
    /// `UNUSED_FUNCTION`.
    UnusedFunction,
    /// `UNUSED_VARIABLE`.
    UnusedVariable,
    /// `USELESS_CAST`.
    UselessCast,
    /// `USELESS_NON_NULL_ASSERTION`.
    UselessNonNullAssertion,
    /// `VALUE_EXPECTED`.
    ValueExpected,
    /// `VALUE_IS_NOT_AN_ARRAY`.
    ValueIsNotAnArray,
    /// `VARIABLE_NAME_EXPECTED`.
    VariableNameExpected,
    /// `VARIABLE_NAME_UNAVAILABLE`.
    VariableNameUnavailable,
    /// `VAR_NAME_EXPECTED`.
    VarNameExpected,
    /// `VAR_NAME_EXPECTED_AFTER_GLOBAL`.
    VarNameExpectedAfterGlobal,
    /// `WHILE_EXPECTED_AFTER_DO`.
    WhileExpectedAfterDo,
    /// `WRONG_ARGUMENT_TYPE`.
    WrongArgumentType,
}

impl ErrorCode {
    /// Every code, in alphabetical order of the official name.
    pub const ALL: &'static [ErrorCode] = &[
        Self::AiInterrupted,
        Self::AiNameExpected,
        Self::AiNotExisting,
        Self::AiTimeout,
        Self::AmbiguousOverload,
        Self::AnnotationArgumentInvalid,
        Self::AnnotationDeprecatedCall,
        Self::AnnotationInvalidContext,
        Self::AnnotationNodiscard,
        Self::AnnotationNotPure,
        Self::AnnotationOverrideNoParent,
        Self::AnnotationTailrecNotTail,
        Self::AnnotationTodo,
        Self::AnnotationUnknown,
        Self::ArrayOutOfBound,
        Self::ArrowExpected,
        Self::AssignSameVariable,
        Self::AssignmentIncompatibleType,
        Self::AssociativeArray,
        Self::BreakOutOfLoop,
        Self::CanNotExecuteValue,
        Self::CannotAssignFinalField,
        Self::CannotAssignFinalValue,
        Self::CannotIterateUnboundedInterval,
        Self::CannotRedefineFunction,
        Self::CantAddInstructionAfterBreak,
        Self::CantAssignValue,
        Self::CaseOrDefaultExpected,
        Self::ClassMemberDoesNotExist,
        Self::ClassStaticMemberDoesNotExist,
        Self::ClosingChevronExpected,
        Self::ClosingParenthesisExpected,
        Self::ClosingSquareBracketExpected,
        Self::CodeTooLarge,
        Self::ColonExpectedAfterCase,
        Self::CommaExpected,
        Self::ComparisonAlwaysFalse,
        Self::ComparisonAlwaysTrue,
        Self::CompileJava,
        Self::ConstructorAlreadyExists,
        Self::ContinueOutOfLoop,
        Self::DangerousConversion,
        Self::DangerousConversionVariable,
        Self::DefaultArgumentNotEnd,
        Self::DivisionByZero,
        Self::DotDotExpected,
        Self::DuplicatedArgument,
        Self::DuplicatedConstructor,
        Self::DuplicatedMethod,
        Self::EndOfClassExpected,
        Self::EndOfInstructionExpected,
        Self::EndOfScriptUnexpected,
        Self::EnumDuplicateValue,
        Self::EnumInvalidValue,
        Self::EnumMixedValues,
        Self::EnumNotExhaustive,
        Self::EnumRestricted,
        Self::EnumTypeMismatch,
        Self::EnumUnknownValue,
        Self::ExtendsLoop,
        Self::FieldAlreadyExists,
        Self::FieldMayNotExist,
        Self::FileNotFound,
        Self::FilePathExpected,
        Self::FileTooLarge,
        Self::FunctionNameExpected,
        Self::FunctionNameUnavailable,
        Self::FunctionNotAvailable,
        Self::FunctionOnlyInMainBlock,
        Self::GlobalOnlyInMainBlock,
        Self::ImpossibleCast,
        Self::ImpossibleCastValues,
        Self::IncludeOnlyInMainBlock,
        Self::IncludeRemovedInV5,
        Self::IncompatibleType,
        Self::InstanceofMustBeClass,
        Self::IntervalInfiniteClosed,
        Self::InvalidChar,
        Self::InvalidNumber,
        Self::InvalidOperator,
        Self::InvalidParameterCount,
        Self::KeywordInExpected,
        Self::KeywordMustBeInClass,
        Self::KeywordUnexpected,
        Self::MapDuplicatedKey,
        Self::MapKeyNotFound,
        Self::MayNotBeCallable,
        Self::MayNotBeIndexable,
        Self::MayNotBeIterable,
        Self::ModificationDuringIteration,
        Self::ModuleVersionMismatch,
        Self::MultipleNumericSeparators,
        Self::NoBlocToClose,
        Self::NoIfBlock,
        Self::None,
        Self::NotCallable,
        Self::NotIndexable,
        Self::NotIterable,
        Self::OpenBlocRemaining,
        Self::OpeningCurlyBracketExpected,
        Self::OpeningParenthesisExpected,
        Self::OperatorInOnInvalidContainer,
        Self::OperatorUnexpected,
        Self::OutOfMemory,
        Self::OverriddenMethodDifferentType,
        Self::OverriddenMethodNarrowerVisibility,
        Self::PackageHeaderMisplaced,
        Self::ParameterNameExpected,
        Self::ParameterNameUnavailable,
        Self::ParenthesisExpectedAfterFunction,
        Self::ParenthesisExpectedAfterParameters,
        Self::PragmaDuplicate,
        Self::PragmaInvalidValue,
        Self::PragmaUnknown,
        Self::PrivateConstructor,
        Self::PrivateField,
        Self::PrivateMethod,
        Self::PrivateStaticField,
        Self::PrivateStaticMethod,
        Self::ProtectedConstructor,
        Self::ProtectedField,
        Self::ProtectedMethod,
        Self::ProtectedStaticField,
        Self::ProtectedStaticMethod,
        Self::ReferenceDeprecated,
        Self::RemovedFunction,
        Self::RemovedFunctionReplacement,
        Self::SimpleArray,
        Self::Stackoverflow,
        Self::StringMethodMustReturnString,
        Self::StringNotClosed,
        Self::SuperNotAvailableParent,
        Self::SwitchDuplicateDefault,
        Self::SymbolNotExported,
        Self::TestAnnotationOutsideTestModule,
        Self::TestDependencyOutsideTests,
        Self::TestFunctionWithParameters,
        Self::TestModuleImported,
        Self::ThisNotAllowedHere,
        Self::TooMuchErrors,
        Self::TooMuchOperations,
        Self::TripleEqualsDeprecated,
        Self::TypeExpected,
        Self::TypeGuardParameterUnknown,
        Self::UnaryOperatorIncompatibleType,
        Self::UncompleteExpression,
        Self::UnknownConstructor,
        Self::UnknownError,
        Self::UnknownField,
        Self::UnknownMethod,
        Self::UnknownOperator,
        Self::UnknownStaticMethod,
        Self::UnknownVariableOrFunction,
        Self::UnusedFunction,
        Self::UnusedVariable,
        Self::UselessCast,
        Self::UselessNonNullAssertion,
        Self::ValueExpected,
        Self::ValueIsNotAnArray,
        Self::VariableNameExpected,
        Self::VariableNameUnavailable,
        Self::VarNameExpected,
        Self::VarNameExpectedAfterGlobal,
        Self::WhileExpectedAfterDo,
        Self::WrongArgumentType,
    ];

    /// The official SCREAMING_CASE name of the code.
    pub fn name(self) -> &'static str {
        match self {
            Self::AiInterrupted => "AI_INTERRUPTED",
            Self::AiNameExpected => "AI_NAME_EXPECTED",
            Self::AiNotExisting => "AI_NOT_EXISTING",
            Self::AiTimeout => "AI_TIMEOUT",
            Self::AmbiguousOverload => "AMBIGUOUS_OVERLOAD",
            Self::AnnotationArgumentInvalid => "ANNOTATION_ARGUMENT_INVALID",
            Self::AnnotationDeprecatedCall => "ANNOTATION_DEPRECATED_CALL",
            Self::AnnotationInvalidContext => "ANNOTATION_INVALID_CONTEXT",
            Self::AnnotationNodiscard => "ANNOTATION_NODISCARD",
            Self::AnnotationNotPure => "ANNOTATION_NOT_PURE",
            Self::AnnotationOverrideNoParent => "ANNOTATION_OVERRIDE_NO_PARENT",
            Self::AnnotationTailrecNotTail => "ANNOTATION_TAILREC_NOT_TAIL",
            Self::AnnotationTodo => "ANNOTATION_TODO",
            Self::AnnotationUnknown => "ANNOTATION_UNKNOWN",
            Self::ArrayOutOfBound => "ARRAY_OUT_OF_BOUND",
            Self::ArrowExpected => "ARROW_EXPECTED",
            Self::AssignSameVariable => "ASSIGN_SAME_VARIABLE",
            Self::AssignmentIncompatibleType => "ASSIGNMENT_INCOMPATIBLE_TYPE",
            Self::AssociativeArray => "ASSOCIATIVE_ARRAY",
            Self::BreakOutOfLoop => "BREAK_OUT_OF_LOOP",
            Self::CanNotExecuteValue => "CAN_NOT_EXECUTE_VALUE",
            Self::CannotAssignFinalField => "CANNOT_ASSIGN_FINAL_FIELD",
            Self::CannotAssignFinalValue => "CANNOT_ASSIGN_FINAL_VALUE",
            Self::CannotIterateUnboundedInterval => "CANNOT_ITERATE_UNBOUNDED_INTERVAL",
            Self::CannotRedefineFunction => "CANNOT_REDEFINE_FUNCTION",
            Self::CantAddInstructionAfterBreak => "CANT_ADD_INSTRUCTION_AFTER_BREAK",
            Self::CantAssignValue => "CANT_ASSIGN_VALUE",
            Self::CaseOrDefaultExpected => "CASE_OR_DEFAULT_EXPECTED",
            Self::ClassMemberDoesNotExist => "CLASS_MEMBER_DOES_NOT_EXIST",
            Self::ClassStaticMemberDoesNotExist => "CLASS_STATIC_MEMBER_DOES_NOT_EXIST",
            Self::ClosingChevronExpected => "CLOSING_CHEVRON_EXPECTED",
            Self::ClosingParenthesisExpected => "CLOSING_PARENTHESIS_EXPECTED",
            Self::ClosingSquareBracketExpected => "CLOSING_SQUARE_BRACKET_EXPECTED",
            Self::CodeTooLarge => "CODE_TOO_LARGE",
            Self::ColonExpectedAfterCase => "COLON_EXPECTED_AFTER_CASE",
            Self::CommaExpected => "COMMA_EXPECTED",
            Self::ComparisonAlwaysFalse => "COMPARISON_ALWAYS_FALSE",
            Self::ComparisonAlwaysTrue => "COMPARISON_ALWAYS_TRUE",
            Self::CompileJava => "COMPILE_JAVA",
            Self::ConstructorAlreadyExists => "CONSTRUCTOR_ALREADY_EXISTS",
            Self::ContinueOutOfLoop => "CONTINUE_OUT_OF_LOOP",
            Self::DangerousConversion => "DANGEROUS_CONVERSION",
            Self::DangerousConversionVariable => "DANGEROUS_CONVERSION_VARIABLE",
            Self::DefaultArgumentNotEnd => "DEFAULT_ARGUMENT_NOT_END",
            Self::DivisionByZero => "DIVISION_BY_ZERO",
            Self::DotDotExpected => "DOT_DOT_EXPECTED",
            Self::DuplicatedArgument => "DUPLICATED_ARGUMENT",
            Self::DuplicatedConstructor => "DUPLICATED_CONSTRUCTOR",
            Self::DuplicatedMethod => "DUPLICATED_METHOD",
            Self::EndOfClassExpected => "END_OF_CLASS_EXPECTED",
            Self::EndOfInstructionExpected => "END_OF_INSTRUCTION_EXPECTED",
            Self::EndOfScriptUnexpected => "END_OF_SCRIPT_UNEXPECTED",
            Self::EnumDuplicateValue => "ENUM_DUPLICATE_VALUE",
            Self::EnumInvalidValue => "ENUM_INVALID_VALUE",
            Self::EnumMixedValues => "ENUM_MIXED_VALUES",
            Self::EnumNotExhaustive => "ENUM_NOT_EXHAUSTIVE",
            Self::EnumRestricted => "ENUM_RESTRICTED",
            Self::EnumTypeMismatch => "ENUM_TYPE_MISMATCH",
            Self::EnumUnknownValue => "ENUM_UNKNOWN_VALUE",
            Self::ExtendsLoop => "EXTENDS_LOOP",
            Self::FieldAlreadyExists => "FIELD_ALREADY_EXISTS",
            Self::FieldMayNotExist => "FIELD_MAY_NOT_EXIST",
            Self::FileNotFound => "FILE_NOT_FOUND",
            Self::FilePathExpected => "FILE_PATH_EXPECTED",
            Self::FileTooLarge => "FILE_TOO_LARGE",
            Self::FunctionNameExpected => "FUNCTION_NAME_EXPECTED",
            Self::FunctionNameUnavailable => "FUNCTION_NAME_UNAVAILABLE",
            Self::FunctionNotAvailable => "FUNCTION_NOT_AVAILABLE",
            Self::FunctionOnlyInMainBlock => "FUNCTION_ONLY_IN_MAIN_BLOCK",
            Self::GlobalOnlyInMainBlock => "GLOBAL_ONLY_IN_MAIN_BLOCK",
            Self::ImpossibleCast => "IMPOSSIBLE_CAST",
            Self::ImpossibleCastValues => "IMPOSSIBLE_CAST_VALUES",
            Self::IncludeOnlyInMainBlock => "INCLUDE_ONLY_IN_MAIN_BLOCK",
            Self::IncludeRemovedInV5 => "INCLUDE_REMOVED_IN_V5",
            Self::IncompatibleType => "INCOMPATIBLE_TYPE",
            Self::InstanceofMustBeClass => "INSTANCEOF_MUST_BE_CLASS",
            Self::IntervalInfiniteClosed => "INTERVAL_INFINITE_CLOSED",
            Self::InvalidChar => "INVALID_CHAR",
            Self::InvalidNumber => "INVALID_NUMBER",
            Self::InvalidOperator => "INVALID_OPERATOR",
            Self::InvalidParameterCount => "INVALID_PARAMETER_COUNT",
            Self::KeywordInExpected => "KEYWORD_IN_EXPECTED",
            Self::KeywordMustBeInClass => "KEYWORD_MUST_BE_IN_CLASS",
            Self::KeywordUnexpected => "KEYWORD_UNEXPECTED",
            Self::MapDuplicatedKey => "MAP_DUPLICATED_KEY",
            Self::MapKeyNotFound => "MAP_KEY_NOT_FOUND",
            Self::MayNotBeCallable => "MAY_NOT_BE_CALLABLE",
            Self::MayNotBeIndexable => "MAY_NOT_BE_INDEXABLE",
            Self::MayNotBeIterable => "MAY_NOT_BE_ITERABLE",
            Self::ModificationDuringIteration => "MODIFICATION_DURING_ITERATION",
            Self::ModuleVersionMismatch => "MODULE_VERSION_MISMATCH",
            Self::MultipleNumericSeparators => "MULTIPLE_NUMERIC_SEPARATORS",
            Self::NoBlocToClose => "NO_BLOC_TO_CLOSE",
            Self::NoIfBlock => "NO_IF_BLOCK",
            Self::None => "NONE",
            Self::NotCallable => "NOT_CALLABLE",
            Self::NotIndexable => "NOT_INDEXABLE",
            Self::NotIterable => "NOT_ITERABLE",
            Self::OpenBlocRemaining => "OPEN_BLOC_REMAINING",
            Self::OpeningCurlyBracketExpected => "OPENING_CURLY_BRACKET_EXPECTED",
            Self::OpeningParenthesisExpected => "OPENING_PARENTHESIS_EXPECTED",
            Self::OperatorInOnInvalidContainer => "OPERATOR_IN_ON_INVALID_CONTAINER",
            Self::OperatorUnexpected => "OPERATOR_UNEXPECTED",
            Self::OutOfMemory => "OUT_OF_MEMORY",
            Self::OverriddenMethodDifferentType => "OVERRIDDEN_METHOD_DIFFERENT_TYPE",
            Self::OverriddenMethodNarrowerVisibility => "OVERRIDDEN_METHOD_NARROWER_VISIBILITY",
            Self::PackageHeaderMisplaced => "PACKAGE_HEADER_MISPLACED",
            Self::ParameterNameExpected => "PARAMETER_NAME_EXPECTED",
            Self::ParameterNameUnavailable => "PARAMETER_NAME_UNAVAILABLE",
            Self::ParenthesisExpectedAfterFunction => "PARENTHESIS_EXPECTED_AFTER_FUNCTION",
            Self::ParenthesisExpectedAfterParameters => "PARENTHESIS_EXPECTED_AFTER_PARAMETERS",
            Self::PragmaDuplicate => "PRAGMA_DUPLICATE",
            Self::PragmaInvalidValue => "PRAGMA_INVALID_VALUE",
            Self::PragmaUnknown => "PRAGMA_UNKNOWN",
            Self::PrivateConstructor => "PRIVATE_CONSTRUCTOR",
            Self::PrivateField => "PRIVATE_FIELD",
            Self::PrivateMethod => "PRIVATE_METHOD",
            Self::PrivateStaticField => "PRIVATE_STATIC_FIELD",
            Self::PrivateStaticMethod => "PRIVATE_STATIC_METHOD",
            Self::ProtectedConstructor => "PROTECTED_CONSTRUCTOR",
            Self::ProtectedField => "PROTECTED_FIELD",
            Self::ProtectedMethod => "PROTECTED_METHOD",
            Self::ProtectedStaticField => "PROTECTED_STATIC_FIELD",
            Self::ProtectedStaticMethod => "PROTECTED_STATIC_METHOD",
            Self::ReferenceDeprecated => "REFERENCE_DEPRECATED",
            Self::RemovedFunction => "REMOVED_FUNCTION",
            Self::RemovedFunctionReplacement => "REMOVED_FUNCTION_REPLACEMENT",
            Self::SimpleArray => "SIMPLE_ARRAY",
            Self::Stackoverflow => "STACKOVERFLOW",
            Self::StringMethodMustReturnString => "STRING_METHOD_MUST_RETURN_STRING",
            Self::StringNotClosed => "STRING_NOT_CLOSED",
            Self::SuperNotAvailableParent => "SUPER_NOT_AVAILABLE_PARENT",
            Self::SwitchDuplicateDefault => "SWITCH_DUPLICATE_DEFAULT",
            Self::SymbolNotExported => "SYMBOL_NOT_EXPORTED",
            Self::TestAnnotationOutsideTestModule => "TEST_ANNOTATION_OUTSIDE_TEST_MODULE",
            Self::TestDependencyOutsideTests => "TEST_DEPENDENCY_OUTSIDE_TESTS",
            Self::TestFunctionWithParameters => "TEST_FUNCTION_WITH_PARAMETERS",
            Self::TestModuleImported => "TEST_MODULE_IMPORTED",
            Self::ThisNotAllowedHere => "THIS_NOT_ALLOWED_HERE",
            Self::TooMuchErrors => "TOO_MUCH_ERRORS",
            Self::TooMuchOperations => "TOO_MUCH_OPERATIONS",
            Self::TripleEqualsDeprecated => "TRIPLE_EQUALS_DEPRECATED",
            Self::TypeExpected => "TYPE_EXPECTED",
            Self::TypeGuardParameterUnknown => "TYPE_GUARD_PARAMETER_UNKNOWN",
            Self::UnaryOperatorIncompatibleType => "UNARY_OPERATOR_INCOMPATIBLE_TYPE",
            Self::UncompleteExpression => "UNCOMPLETE_EXPRESSION",
            Self::UnknownConstructor => "UNKNOWN_CONSTRUCTOR",
            Self::UnknownError => "UNKNOWN_ERROR",
            Self::UnknownField => "UNKNOWN_FIELD",
            Self::UnknownMethod => "UNKNOWN_METHOD",
            Self::UnknownOperator => "UNKNOWN_OPERATOR",
            Self::UnknownStaticMethod => "UNKNOWN_STATIC_METHOD",
            Self::UnknownVariableOrFunction => "UNKNOWN_VARIABLE_OR_FUNCTION",
            Self::UnusedFunction => "UNUSED_FUNCTION",
            Self::UnusedVariable => "UNUSED_VARIABLE",
            Self::UselessCast => "USELESS_CAST",
            Self::UselessNonNullAssertion => "USELESS_NON_NULL_ASSERTION",
            Self::ValueExpected => "VALUE_EXPECTED",
            Self::ValueIsNotAnArray => "VALUE_IS_NOT_AN_ARRAY",
            Self::VariableNameExpected => "VARIABLE_NAME_EXPECTED",
            Self::VariableNameUnavailable => "VARIABLE_NAME_UNAVAILABLE",
            Self::VarNameExpected => "VAR_NAME_EXPECTED",
            Self::VarNameExpectedAfterGlobal => "VAR_NAME_EXPECTED_AFTER_GLOBAL",
            Self::WhileExpectedAfterDo => "WHILE_EXPECTED_AFTER_DO",
            Self::WrongArgumentType => "WRONG_ARGUMENT_TYPE",
        }
    }

    /// Looks a code up by its official name.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|c| c.name() == name)
    }

    /// The reference's ordinal for this code, when the specification states it.
    ///
    /// Ordinals not documented by the specification return `None`.
    pub fn ordinal(self) -> Option<u16> {
        match self {
            Self::AiInterrupted => Some(64),
            Self::AiNameExpected => Some(15),
            Self::AiNotExisting => Some(16),
            Self::AiTimeout => Some(65),
            Self::AnnotationArgumentInvalid => Some(180),
            Self::AnnotationNotPure => Some(185),
            Self::AnnotationInvalidContext => Some(154),
            Self::AnnotationUnknown => Some(153),
            Self::ArrayOutOfBound => Some(96),
            Self::ArrowExpected => Some(110),
            Self::AssociativeArray => Some(31),
            Self::BreakOutOfLoop => Some(12),
            Self::CanNotExecuteValue => Some(58),
            Self::CannotAssignFinalField => Some(107),
            Self::CannotIterateUnboundedInterval => Some(140),
            Self::CantAddInstructionAfterBreak => Some(36),
            Self::CaseOrDefaultExpected => Some(146),
            Self::ClosingChevronExpected => Some(120),
            Self::ClosingParenthesisExpected => Some(17),
            Self::ClosingSquareBracketExpected => Some(18),
            Self::ColonExpectedAfterCase => Some(147),
            Self::CommaExpected => Some(123),
            Self::CompileJava => Some(62),
            Self::ConstructorAlreadyExists => Some(43),
            Self::ContinueOutOfLoop => Some(13),
            Self::DivisionByZero => Some(57),
            Self::DotDotExpected => Some(143),
            Self::EndOfClassExpected => Some(44),
            Self::EndOfInstructionExpected => Some(11),
            Self::EndOfScriptUnexpected => Some(10),
            Self::EnumDuplicateValue => Some(188),
            Self::EnumInvalidValue => Some(186),
            Self::EnumMixedValues => Some(187),
            Self::EnumNotExhaustive => Some(189),
            Self::EnumRestricted => Some(190),
            Self::EnumTypeMismatch => Some(191),
            Self::EnumUnknownValue => Some(192),
            Self::FunctionNameExpected => Some(6),
            Self::FunctionNameUnavailable => Some(1),
            Self::FunctionOnlyInMainBlock => Some(19),
            Self::GlobalOnlyInMainBlock => Some(27),
            Self::ImpossibleCast => Some(122),
            Self::ImpossibleCastValues => Some(130),
            Self::IncludeOnlyInMainBlock => Some(14),
            Self::IncludeRemovedInV5 => Some(165),
            Self::InstanceofMustBeClass => Some(74),
            Self::IntervalInfiniteClosed => Some(142),
            Self::InvalidChar => Some(41),
            Self::InvalidNumber => Some(42),
            Self::InvalidOperator => Some(77),
            Self::KeywordInExpected => Some(24),
            Self::KeywordMustBeInClass => Some(48),
            Self::KeywordUnexpected => Some(23),
            Self::MapDuplicatedKey => Some(97),
            Self::MapKeyNotFound => Some(182),
            Self::ModificationDuringIteration => Some(111),
            Self::ModuleVersionMismatch => Some(169),
            Self::MultipleNumericSeparators => Some(104),
            Self::NoBlocToClose => Some(9),
            Self::NoIfBlock => Some(26),
            Self::NotIterable => Some(75),
            Self::OpenBlocRemaining => Some(8),
            Self::OpeningCurlyBracketExpected => Some(4),
            Self::OpeningParenthesisExpected => Some(3),
            Self::OperatorInOnInvalidContainer => Some(139),
            Self::OperatorUnexpected => Some(34),
            Self::OutOfMemory => Some(103),
            Self::PackageHeaderMisplaced => Some(176),
            Self::ParameterNameExpected => Some(5),
            Self::ParenthesisExpectedAfterFunction => Some(32),
            Self::ParenthesisExpectedAfterParameters => Some(7),
            Self::PragmaDuplicate => Some(149),
            Self::PragmaInvalidValue => Some(151),
            Self::PragmaUnknown => Some(150),
            Self::PrivateField => Some(78),
            Self::PrivateMethod => Some(82),
            Self::PrivateStaticField => Some(80),
            Self::ProtectedField => Some(79),
            Self::ProtectedMethod => Some(83),
            Self::ProtectedStaticField => Some(81),
            Self::ReferenceDeprecated => Some(53),
            Self::SimpleArray => Some(30),
            Self::Stackoverflow => Some(76),
            Self::StringMethodMustReturnString => Some(71),
            Self::StringNotClosed => Some(144),
            Self::SuperNotAvailableParent => Some(49),
            Self::SwitchDuplicateDefault => Some(160),
            Self::TestModuleImported => Some(178),
            Self::TooMuchErrors => Some(137),
            Self::TooMuchOperations => Some(101),
            Self::TypeExpected => Some(121),
            Self::TypeGuardParameterUnknown => Some(167),
            Self::UncompleteExpression => Some(37),
            Self::UnknownConstructor => Some(73),
            Self::UnknownError => Some(99),
            Self::UnknownField => Some(72),
            Self::UnknownMethod => Some(69),
            Self::UnknownStaticMethod => Some(70),
            Self::UnknownVariableOrFunction => Some(33),
            Self::ValueExpected => Some(35),
            Self::ValueIsNotAnArray => Some(92),
            Self::VariableNameExpected => Some(20),
            Self::VariableNameUnavailable => Some(21),
            Self::VarNameExpected => Some(29),
            Self::VarNameExpectedAfterGlobal => Some(28),
            Self::WhileExpectedAfterDo => Some(25),
            Self::WrongArgumentType => Some(98),
            _ => None,
        }
    }

    /// `true` when the specification lists this code among the lexer / pragma / parser
    /// diagnostics (spec §1.2, §2.9, §8.2), i.e. when this crate may emit it.
    ///
    /// Some of these codes are *also* emitted by later phases (e.g.
    /// `VARIABLE_NAME_UNAVAILABLE` for local redeclarations, spec §7.6).
    pub fn is_parse_level(self) -> bool {
        matches!(
            self,
            Self::AiNameExpected
                | Self::AiNotExisting
                | Self::AiTimeout
                | Self::AnnotationArgumentInvalid
                | Self::AnnotationInvalidContext
                | Self::AnnotationUnknown
                | Self::ArrowExpected
                | Self::AssociativeArray
                | Self::BreakOutOfLoop
                | Self::CantAddInstructionAfterBreak
                | Self::CaseOrDefaultExpected
                | Self::ClosingChevronExpected
                | Self::ClosingParenthesisExpected
                | Self::ClosingSquareBracketExpected
                | Self::ColonExpectedAfterCase
                | Self::CommaExpected
                | Self::ConstructorAlreadyExists
                | Self::ContinueOutOfLoop
                | Self::DotDotExpected
                | Self::EndOfClassExpected
                | Self::EndOfInstructionExpected
                | Self::EndOfScriptUnexpected
                | Self::FunctionNameExpected
                | Self::FunctionNameUnavailable
                | Self::FunctionOnlyInMainBlock
                | Self::GlobalOnlyInMainBlock
                | Self::IncludeOnlyInMainBlock
                | Self::IncludeRemovedInV5
                | Self::InvalidChar
                | Self::InvalidNumber
                | Self::KeywordInExpected
                | Self::KeywordMustBeInClass
                | Self::KeywordUnexpected
                | Self::MapDuplicatedKey
                | Self::ModuleVersionMismatch
                | Self::MultipleNumericSeparators
                | Self::NoBlocToClose
                | Self::NoIfBlock
                | Self::OpenBlocRemaining
                | Self::OpeningCurlyBracketExpected
                | Self::OpeningParenthesisExpected
                | Self::OperatorUnexpected
                | Self::PackageHeaderMisplaced
                | Self::ParameterNameExpected
                | Self::ParenthesisExpectedAfterFunction
                | Self::ParenthesisExpectedAfterParameters
                | Self::PragmaDuplicate
                | Self::PragmaInvalidValue
                | Self::PragmaUnknown
                | Self::ReferenceDeprecated
                | Self::SimpleArray
                | Self::StringNotClosed
                | Self::SuperNotAvailableParent
                | Self::SwitchDuplicateDefault
                | Self::TestModuleImported
                | Self::TooMuchErrors
                | Self::TypeExpected
                | Self::TypeGuardParameterUnknown
                | Self::UncompleteExpression
                | Self::UnknownVariableOrFunction
                | Self::ValueExpected
                | Self::VariableNameExpected
                | Self::VariableNameUnavailable
                | Self::VarNameExpected
                | Self::VarNameExpectedAfterGlobal
                | Self::WhileExpectedAfterDo
        )
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}
