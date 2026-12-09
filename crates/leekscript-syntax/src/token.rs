//! Tokens produced by the lexer (spec §0.3, §2).

use crate::span::Span;

/// Keywords with their own token kind (spec §2.4). `and`, `or`, `xor` and `instanceof` are
/// keywords too but are lexed as [`TokenKind::Operator`] tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum Keyword {
    As,
    Var,
    Global,
    Return,
    For,
    If,
    While,
    In,
    Break,
    Continue,
    True,
    False,
    Do,
    Function,
    Not,
    Null,
    Else,
    Include,
    Constructor,
    Static,
    Super,
    Class,
    Extends,
    New,
    This,
    Private,
    Protected,
    Public,
    Final,
    Abstract,
    Await,
    Import,
    Export,
    Goto,
    Switch,
    Catch,
    Const,
    Char,
    Enum,
    Eval,
    Case,
    Float,
    Double,
    Byte,
    Try,
    Void,
    With,
    Yield,
    Finally,
    Interface,
    Long,
    Let,
    Native,
    Package,
    Implements,
    Int,
    Short,
    Throws,
    Throw,
    Transient,
    Volatile,
    Default,
    Synchronized,
    Typeof,
    Match,
}

/// What a keyword word lexes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeywordLex {
    /// A keyword token kind.
    Kw(Keyword),
    /// An operator token with this text (`and` → `&&`, `or` → `||`, `xor`, `instanceof`).
    Op(&'static str),
}

/// Keyword table: word, minimum version, lexing (spec §2.4, `LexicalParser.java:70-141`).
pub(crate) const KEYWORDS: &[(&str, u32, KeywordLex)] = &[
    ("and", 1, KeywordLex::Op("&&")),
    ("or", 1, KeywordLex::Op("||")),
    ("xor", 1, KeywordLex::Op("xor")),
    ("as", 1, KeywordLex::Kw(Keyword::As)),
    ("var", 1, KeywordLex::Kw(Keyword::Var)),
    ("global", 1, KeywordLex::Kw(Keyword::Global)),
    ("return", 1, KeywordLex::Kw(Keyword::Return)),
    ("for", 1, KeywordLex::Kw(Keyword::For)),
    ("if", 1, KeywordLex::Kw(Keyword::If)),
    ("while", 1, KeywordLex::Kw(Keyword::While)),
    ("in", 1, KeywordLex::Kw(Keyword::In)),
    ("break", 1, KeywordLex::Kw(Keyword::Break)),
    ("continue", 1, KeywordLex::Kw(Keyword::Continue)),
    ("true", 1, KeywordLex::Kw(Keyword::True)),
    ("false", 1, KeywordLex::Kw(Keyword::False)),
    ("do", 1, KeywordLex::Kw(Keyword::Do)),
    ("function", 1, KeywordLex::Kw(Keyword::Function)),
    ("not", 1, KeywordLex::Kw(Keyword::Not)),
    ("null", 1, KeywordLex::Kw(Keyword::Null)),
    ("else", 1, KeywordLex::Kw(Keyword::Else)),
    ("include", 1, KeywordLex::Kw(Keyword::Include)),
    ("instanceof", 2, KeywordLex::Op("instanceof")),
    ("constructor", 2, KeywordLex::Kw(Keyword::Constructor)),
    ("static", 2, KeywordLex::Kw(Keyword::Static)),
    ("super", 2, KeywordLex::Kw(Keyword::Super)),
    ("class", 2, KeywordLex::Kw(Keyword::Class)),
    ("extends", 2, KeywordLex::Kw(Keyword::Extends)),
    ("new", 2, KeywordLex::Kw(Keyword::New)),
    ("this", 2, KeywordLex::Kw(Keyword::This)),
    ("private", 2, KeywordLex::Kw(Keyword::Private)),
    ("protected", 2, KeywordLex::Kw(Keyword::Protected)),
    ("public", 2, KeywordLex::Kw(Keyword::Public)),
    ("final", 3, KeywordLex::Kw(Keyword::Final)),
    ("abstract", 3, KeywordLex::Kw(Keyword::Abstract)),
    ("await", 3, KeywordLex::Kw(Keyword::Await)),
    ("import", 3, KeywordLex::Kw(Keyword::Import)),
    ("export", 3, KeywordLex::Kw(Keyword::Export)),
    ("goto", 3, KeywordLex::Kw(Keyword::Goto)),
    ("switch", 3, KeywordLex::Kw(Keyword::Switch)),
    ("catch", 3, KeywordLex::Kw(Keyword::Catch)),
    ("const", 3, KeywordLex::Kw(Keyword::Const)),
    ("char", 3, KeywordLex::Kw(Keyword::Char)),
    ("enum", 3, KeywordLex::Kw(Keyword::Enum)),
    ("eval", 3, KeywordLex::Kw(Keyword::Eval)),
    ("case", 3, KeywordLex::Kw(Keyword::Case)),
    ("float", 3, KeywordLex::Kw(Keyword::Float)),
    ("double", 3, KeywordLex::Kw(Keyword::Double)),
    ("byte", 3, KeywordLex::Kw(Keyword::Byte)),
    ("try", 3, KeywordLex::Kw(Keyword::Try)),
    ("void", 3, KeywordLex::Kw(Keyword::Void)),
    ("with", 3, KeywordLex::Kw(Keyword::With)),
    ("yield", 3, KeywordLex::Kw(Keyword::Yield)),
    ("finally", 3, KeywordLex::Kw(Keyword::Finally)),
    ("interface", 3, KeywordLex::Kw(Keyword::Interface)),
    ("long", 3, KeywordLex::Kw(Keyword::Long)),
    ("let", 3, KeywordLex::Kw(Keyword::Let)),
    ("native", 3, KeywordLex::Kw(Keyword::Native)),
    ("package", 3, KeywordLex::Kw(Keyword::Package)),
    ("implements", 3, KeywordLex::Kw(Keyword::Implements)),
    ("int", 3, KeywordLex::Kw(Keyword::Int)),
    ("short", 3, KeywordLex::Kw(Keyword::Short)),
    ("throws", 3, KeywordLex::Kw(Keyword::Throws)),
    ("throw", 3, KeywordLex::Kw(Keyword::Throw)),
    // Spec §2.4 rule 2: `transient` gets the kind of `throws` in the reference; no grammar rule
    // distinguishes them, so it keeps its own variant here.
    ("transient", 3, KeywordLex::Kw(Keyword::Transient)),
    ("volatile", 3, KeywordLex::Kw(Keyword::Volatile)),
    ("default", 3, KeywordLex::Kw(Keyword::Default)),
    ("synchronized", 3, KeywordLex::Kw(Keyword::Synchronized)),
    ("typeof", 3, KeywordLex::Kw(Keyword::Typeof)),
    ("match", 5, KeywordLex::Kw(Keyword::Match)),
];

/// Reserved-word list used by the "is this a keyword" test (spec §2.4 rule 5).
pub(crate) const RESERVED_WORDS: &[&str] = &[
    "abstract",
    "and",
    "as",
    "await",
    "break",
    "byte",
    "case",
    "catch",
    "char",
    "class",
    "const",
    "constructor",
    "continue",
    "default",
    "do",
    "double",
    "else",
    "enum",
    "eval",
    "export",
    "extends",
    "false",
    "final",
    "finally",
    "float",
    "for",
    "function",
    "global",
    "goto",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "int",
    "interface",
    "let",
    "long",
    "native",
    "new",
    "not",
    "null",
    "or",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "short",
    "static",
    "super",
    "switch",
    "synchronized",
    "this",
    "throw",
    "throws",
    "transient",
    "true",
    "try",
    "typeof",
    "var",
    "void",
    "volatile",
    "while",
    "with",
    "xor",
    "yield",
];

/// Whether `word` is a reserved word of the language (spec §2.4): it cannot name a variable,
/// function or class.
pub fn is_reserved_word(word: &str) -> bool {
    RESERVED_WORDS.contains(&word)
}

/// `true` when `word` is in the lexer's keyword table (any version, case-insensitive), the test
/// used by spec §4.2 rule 1.
pub(crate) fn is_lexer_keyword(word: &str) -> bool {
    let lower = word.to_lowercase();
    KEYWORDS.iter().any(|(w, _, _)| *w == lower)
}

/// Token kinds (spec §0.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenKind {
    /// Identifier (the reference's `STRING`).
    Ident,
    /// String literal, quotes included (the reference's `VAR_STRING`).
    Str,
    /// Number literal text.
    Number,
    /// Operator text (also `xor`, `instanceof`, and `&&`/`||` produced by `and`/`or`; in v1–2
    /// an upper-case `XOR` / `INSTANCEOF` keeps its spelling and maps to no operator).
    Operator,
    /// `->` or `=>`.
    Arrow,
    /// `.`
    Dot,
    /// `..`
    DotDot,
    /// `(`
    LParen,
    /// `)`
    RParen,
    /// `[`
    LBracket,
    /// `]`
    RBracket,
    /// `{`
    LBrace,
    /// `}`
    RBrace,
    /// `,`
    Comma,
    /// `;`
    Semi,
    /// `∞`
    Infinity,
    /// `π`
    Pi,
    /// A keyword with its own kind.
    Keyword(Keyword),
    /// Synthetic end of file.
    Eof,
}

/// A token.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    /// Kind.
    pub kind: TokenKind,
    /// Token text as the parser sees it (`and` is `&&`; synthetic interpolation chunks are
    /// re-quoted).
    pub text: String,
    /// Source range.
    pub span: Span,
    /// `true` for tokens synthesised by v5 string interpolation (spec §2.6).
    pub synthetic: bool,
}

impl Token {
    /// `true` when the token is an operator with exactly this text.
    pub fn is_op(&self, text: &str) -> bool {
        self.kind == TokenKind::Operator && self.text == text
    }

    /// `true` when the token is this keyword.
    pub fn is_kw(&self, kw: Keyword) -> bool {
        self.kind == TokenKind::Keyword(kw)
    }

    /// `true` for an identifier with exactly this text.
    pub fn is_ident(&self, text: &str) -> bool {
        self.kind == TokenKind::Ident && self.text == text
    }
}
