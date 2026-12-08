//! LeekScript lexer, parser and syntax tree for language versions 4 and 5.
//!
//! This crate is a clean-room implementation of the reference LeekScript front end, written from
//! the project's specification (`docs/spec/syntax.md`). It reproduces the reference grammar
//! *including its quirks* (operator-tree precedence, `>>` assembled from `>` tokens, optional
//! commas, statements without terminators, version-gated keywords…) and emits the parse-level
//! diagnostics with the official error codes, in the reference's emission order.
//!
//! ```
//! use leekscript_syntax::{parse, ParseOptions, Version};
//!
//! let parsed = parse("var a = 1 + 2 * 3 return a", &ParseOptions::new(Version::V4));
//! assert!(parsed.diagnostics.is_empty());
//! assert_eq!(parsed.program.statements.len(), 2);
//! ```
//!
//! # Pipeline
//!
//! [`parse`] runs, in order (spec §3.1): pragmas (§1.2), the lexer (§2), the *first pass* that
//! pre-registers top-level functions, classes and globals (hoisting, §3.2; exposed as
//! [`ast::Hoisted`]), then the *second pass* that builds the tree. Diagnostics are kept in
//! emission order: pragmas, lexer, first pass, second pass. A fatal parse error stops parsing;
//! the tree is then truncated after the last complete top-level statement.
//!
//! Name resolution and type analysis (spec §7, §9) are out of scope: they belong to the analysis
//! crate, which consumes [`ast::Program`]. [`ErrorCode`] nevertheless lists every official code.

pub mod ast;
pub mod diagnostic;
pub mod lexer;
mod number;
mod parser;
pub mod pragma;
pub mod span;
pub mod token;
pub mod version;

pub use ast::Program;
pub use diagnostic::{Diagnostic, ErrorCode, Severity};
pub use span::{LineCol, LineIndex, Span};
pub use version::{ParseOptions, Version};

/// The result of [`parse`].
#[derive(Debug, Clone)]
pub struct Parsed {
    /// The syntax tree (truncated at a fatal error).
    pub program: Program,
    /// Diagnostics in the reference's emission order.
    pub diagnostics: Vec<Diagnostic>,
    /// Effective version (host version, possibly overridden by a `// @version` pragma).
    pub version: Version,
    /// Effective strict mode (host flag or `// @strict` pragma).
    pub strict: bool,
}

impl Parsed {
    /// The first ERROR-level diagnostic — the one the reference reports when compilation fails
    /// (spec §8.1 rule 4).
    pub fn first_error(&self) -> Option<&Diagnostic> {
        self.diagnostics.iter().find(|d| d.is_error())
    }

    /// `true` when no ERROR-level diagnostic was produced.
    pub fn is_ok(&self) -> bool {
        self.first_error().is_none()
    }
}

/// Parses a LeekScript source file.
///
/// Pragmas may override the version and turn strict mode on (spec §1.2). A `// @version` pragma
/// naming a version this crate does not implement (1–3) is accepted without diagnostic but
/// ignored: the host version is used.
pub fn parse(source: &str, options: &ParseOptions) -> Parsed {
    let max_version = if options.allow_unreleased { 5 } else { 4 };
    let pragmas = pragma::read_pragmas(source, max_version);
    let version = pragmas
        .version
        .and_then(Version::from_number)
        .unwrap_or(options.version);
    let strict = options.strict || pragmas.strict;
    let lexed = lexer::lex(source, version);
    let mut diagnostics = pragmas.diagnostics;
    diagnostics.extend(lexed.diagnostics);
    let mut parser = parser::Parser::new(source, lexed.tokens, version, diagnostics);
    let statements = parser.run();
    let program = Program {
        statements,
        comments: lexed.comments,
        pragmas: pragmas.pragmas,
        hoisted: std::mem::take(&mut parser.hoisted),
        span: Span::new(0, source.len()),
    };
    Parsed {
        program,
        diagnostics: parser.diags,
        version,
        strict,
    }
}

#[cfg(test)]
mod tests;
