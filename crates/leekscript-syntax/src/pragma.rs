//! Pragmas (`// @version:5`, `// @strict`), read from the raw text before lexing (spec §1.2).

use crate::diagnostic::{Diagnostic, ErrorCode};
use crate::span::Span;

/// A pragma line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pragma {
    /// Pragma name (`version`, `strict`, …).
    pub name: String,
    /// Value after `:`, if any.
    pub value: Option<String>,
    /// The whole line.
    pub span: Span,
}

/// Result of [`read_pragmas`].
#[derive(Debug, Clone, Default)]
pub(crate) struct Pragmas {
    pub pragmas: Vec<Pragma>,
    pub version: Option<u32>,
    pub strict: bool,
    pub diagnostics: Vec<Diagnostic>,
}

/// Matches a whole line against the pragma shape; returns (name, value, offset of `@`).
fn match_line(line: &str) -> Option<(&str, Option<&str>, usize)> {
    let ws = |c: char| c.is_whitespace();
    let t = line.trim_start_matches(ws);
    let t = t.strip_prefix("//")?;
    let t = t.trim_start_matches(ws);
    let at = line.len() - t.len();
    let t = t.strip_prefix('@')?;
    let name_len = t
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_alphabetic() || c == '_' || (i > 0 && c.is_ascii_digit())))
        .map_or(t.len(), |(i, _)| i);
    if name_len == 0 || t.as_bytes()[0].is_ascii_digit() {
        return None;
    }
    let name = &t[..name_len];
    let rest = t[name_len..].trim_start_matches(ws);
    if rest.is_empty() {
        return Some((name, None, at));
    }
    let rest = rest.strip_prefix(':')?.trim_start_matches(ws);
    let value_len = rest.find(ws).unwrap_or(rest.len());
    if value_len == 0 || !rest[value_len..].trim_start_matches(ws).is_empty() {
        return None;
    }
    Some((name, Some(&rest[..value_len]), at))
}

/// Reads the pragmas of `source` (spec §1.2). `max_version` is 5 when the owner may use
/// unreleased versions, 4 otherwise.
pub(crate) fn read_pragmas(source: &str, max_version: u32) -> Pragmas {
    let mut out = Pragmas::default();
    let mut offset = 0;
    let mut strict_seen = false;
    for line in source.split('\n') {
        let line_start = offset;
        offset += line.len() + 1;
        let Some((name, value, at)) = match_line(line) else {
            continue;
        };
        let span = Span::new(line_start, line_start + line.len());
        // Spec §1.2 rule 3: the reference reports `(index of '@') + 1 … line length + 1`
        // (1-based, end-exclusive columns). Spans here cover `@` … end of line.
        let diag_span = Span::new(line_start + at, line_start + line.len());
        out.pragmas.push(Pragma {
            name: name.to_string(),
            value: value.map(str::to_string),
            span,
        });
        match name {
            "version" => {
                if out.version.is_some() {
                    out.diagnostics.push(
                        Diagnostic::error(ErrorCode::PragmaDuplicate, diag_span)
                            .with_params(vec!["version".into()]),
                    );
                    continue;
                }
                match value.and_then(|v| v.parse::<i32>().ok()) {
                    Some(v) if v >= 1 && v as u32 <= max_version => out.version = Some(v as u32),
                    _ => out.diagnostics.push(
                        Diagnostic::error(ErrorCode::PragmaInvalidValue, diag_span)
                            .with_params(vec!["version".into(), value.unwrap_or("").to_string()]),
                    ),
                }
            }
            "strict" => {
                if strict_seen {
                    out.diagnostics.push(
                        Diagnostic::error(ErrorCode::PragmaDuplicate, diag_span)
                            .with_params(vec!["strict".into()]),
                    );
                } else if let Some(v) = value {
                    out.diagnostics.push(
                        Diagnostic::error(ErrorCode::PragmaInvalidValue, diag_span)
                            .with_params(vec!["strict".into(), v.to_string()]),
                    );
                } else {
                    strict_seen = true;
                    out.strict = true;
                }
            }
            _ => out.diagnostics.push(
                Diagnostic::warning(ErrorCode::PragmaUnknown, diag_span)
                    .with_params(vec![name.to_string()]),
            ),
        }
    }
    out
}
