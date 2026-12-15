//! LeekScript formatter (unofficial), for language versions 1 to 5.
//!
//! [`format()`] re-lays out a file: indentation, spacing, line breaks and blank lines. It never
//! adds, removes or changes a token: semicolons, parentheses, commas and the spelling of
//! keywords (`and`, v1–2 upper case) stay as written, so the formatted file parses to the same
//! tree. Every comment is kept. Each result is verified before it is returned — it must parse
//! to the same tree (spans aside), with the same comments, pragmas and parse diagnostics —
//! otherwise [`FormatError::Unsafe`] is returned and nothing should be written. Files with
//! syntax errors are not formatted.
//!
//! # Style
//!
//! * One statement per line; at most one empty line kept between statements, none at the
//!   start or end of a block.
//! * Blocks indented by one level ([`Config::indent_style`], [`Config::indent_width`]); `{` on
//!   the head's line or on its own line ([`Config::brace_style`]); empty blocks as `{}`.
//! * Spaces around binary and assignment operators, after commas and control keywords; none
//!   inside brackets: `if (a > 0) f(x, [1, 2], {k: 1})`.
//! * A brace-less body stays on its head's line when it was written there and fits, else goes
//!   on the next line, indented; `else` follows a `}` on the same line.
//! * Lines longer than [`Config::max_width`] break: argument, parameter and literal lists one
//!   item per line, operator chains after the operators, ternaries before `?` and `:`. A
//!   function literal as last argument stays on the call's line.
//! * Comments stay where they are relative to the code: trailing comments on their line,
//!   own-line comments on their own line (re-indented), inline block comments inline.
//! * Documentation comments over several lines ([`Config::doc_comments`]): ` * ` aligned under
//!   the opening, paragraphs rewrapped to [`Config::max_width`] (continuation lines under the
//!   text after a `@command`), `@param` descriptions aligned, one empty line between the brief
//!   and the details; `@code` blocks, lists' structure, tables and one-line commands such as
//!   `@file` kept. Only spaces and line breaks change in them.
//! * v5 interpolated strings are kept verbatim.
//!
//! ```
//! use leekscript_fmt::{format, Config};
//!
//! let out = format("var a=1+2 // sum\nif(a>2){return a}", &Config::default()).unwrap();
//! assert_eq!(out, "var a = 1 + 2 // sum\nif (a > 2) {\n\treturn a\n}\n");
//! ```

mod config;
mod doc;
mod doc_comment;
mod layout;

pub use config::{BraceStyle, Config, IndentStyle};

use leekscript_syntax::token::{Keyword, TokenKind};
use leekscript_syntax::{Diagnostic, ParseOptions, Parsed, Version, parse_with_classes};

/// Why a file was not formatted.
#[derive(Debug, Clone, PartialEq)]
pub enum FormatError {
    /// The file has syntax errors (the parse diagnostics of level error).
    Syntax(Vec<Diagnostic>),
    /// The formatter's own safety check failed (a bug): the output would not have the same
    /// tokens or comments. The message says what differed.
    Unsafe(String),
}

impl std::fmt::Display for FormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FormatError::Syntax(d) => write!(f, "syntax errors ({}): not formatted", d.len()),
            FormatError::Unsafe(m) => write!(f, "formatter self-check failed: {m}"),
        }
    }
}

impl std::error::Error for FormatError {}

/// Formats a LeekScript file. The version is read from its `// @version` pragma, else
/// [`Config::version`].
///
/// Files with syntax errors are not formatted ([`FormatError::Syntax`]). The result is
/// verified: it must parse to the same tree (spans aside), with the same comments and parse
/// diagnostics, else [`FormatError::Unsafe`].
pub fn format(source: &str, config: &Config) -> Result<String, FormatError> {
    format_with_classes(source, config, &[])
}

/// Like [`format()`], for a file of a multi-file program: `classes` are the class names declared
/// by the program's other files (see [`declared_classes`]), which the file may use as types.
pub fn format_with_classes(
    source: &str,
    config: &Config,
    classes: &[&str],
) -> Result<String, FormatError> {
    let options = parse_options(config);
    // lsx: the file's enums and interfaces are types too, and the prelude's.
    let own;
    let classes = if config.lsx {
        own = declared_classes(source, Version::V5);
        let mut all: Vec<&str> = classes.to_vec();
        all.extend(own.iter().map(String::as_str));
        all.extend(["Option", "Result"]);
        all
    } else {
        classes.to_vec()
    };
    let classes = classes.as_slice();
    let parsed = parse_with_classes(source, &options, classes);
    let errors: Vec<Diagnostic> = parsed
        .diagnostics
        .iter()
        .filter(|d| d.is_error())
        .cloned()
        .collect();
    if !errors.is_empty() {
        return Err(FormatError::Syntax(errors));
    }
    let doc = layout::Layout::new(source, parsed.version, config, &parsed.program)
        .program(&parsed.program);
    let out = doc::print(&doc, config);
    let again = parse_with_classes(&out, &options, classes);
    if let Some(what) = difference(source, &parsed, &out, &again) {
        return Err(FormatError::Unsafe(what));
    }
    Ok(out)
}

/// The names of the classes a file declares (`class Name`, `enum Name`, `interface Name`),
/// read from its tokens: what
/// [`format_with_classes`] needs from the other files of a program.
pub fn declared_classes(source: &str, version: Version) -> Vec<String> {
    let lexed = leekscript_syntax::lexer::lex(source, version);
    lexed
        .tokens
        .windows(2)
        .filter(|w| {
            // `enum` / `interface` too: lsx types (v5 enums).
            (w[0].kind == TokenKind::Keyword(Keyword::Class)
                || w[0].text == "enum"
                || w[0].text == "interface")
                && w[1].kind == TokenKind::Ident
        })
        .map(|w| w[1].text.clone())
        .collect()
}

/// Whether `source` is already formatted (formatting would not change it).
pub fn is_formatted(source: &str, config: &Config) -> Result<bool, FormatError> {
    Ok(format(source, config)? == source)
}

fn parse_options(config: &Config) -> ParseOptions {
    ParseOptions {
        version: if config.lsx {
            Version::V5
        } else {
            config.version
        },
        strict: false,
        allow_unreleased: true,
        lsx: config.lsx,
    }
}

/// What differs between two parses that must be equivalent (`None`: nothing).
fn difference(a_src: &str, a: &Parsed, b_src: &str, b: &Parsed) -> Option<String> {
    if a.version != b.version || a.strict != b.strict {
        return Some("version or strict mode".into());
    }
    let comments = |src: &str, p: &Parsed| -> Vec<String> {
        p.program
            .comments
            .iter()
            .map(|c| {
                let text = src[c.span.start as usize..c.span.end as usize].trim_end();
                // A documentation block may be rewrapped: its words must stay.
                doc_comment::words(text).unwrap_or_else(|| text.to_string())
            })
            .collect()
    };
    if comments(a_src, a) != comments(b_src, b) {
        return Some("comments".into());
    }
    let codes = |p: &Parsed| -> Vec<String> {
        p.diagnostics
            .iter()
            .map(|d| format!("{:?} {:?}", d.code, d.params))
            .collect()
    };
    if codes(a) != codes(b) {
        return Some("parse diagnostics".into());
    }
    if tree_text(&a.program) != tree_text(&b.program) {
        return Some("syntax tree".into());
    }
    None
}

/// The syntax tree as text without its spans (comments excluded: they are compared apart).
pub fn tree_text(program: &leekscript_syntax::Program) -> String {
    let mut p = program.clone();
    p.comments.clear();
    for pr in &mut p.pragmas {
        pr.span = leekscript_syntax::Span::default();
    }
    strip_spans(&format!("{:?}", p))
}

/// Removes every `Span { start: …, end: … }` from a debug rendering.
fn strip_spans(s: &str) -> String {
    const PAT: &str = "Span { start: ";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(PAT) {
        out.push_str(&rest[..i]);
        out.push_str("Span");
        let after = &rest[i + PAT.len()..];
        match after.find('}') {
            Some(j) => rest = &after[j + 1..],
            None => {
                rest = after;
                break;
            }
        }
    }
    out.push_str(rest);
    out
}
