//! The lexer (spec §2).

use crate::ast::{Comment, CommentKind};
use crate::diagnostic::{Diagnostic, ErrorCode};
use crate::span::Span;
use crate::token::{KEYWORDS, KeywordLex, Token, TokenKind};
use crate::version::Version;

/// Result of [`lex`].
#[derive(Debug, Clone, Default)]
pub struct Lexed {
    /// Tokens, ending with one [`TokenKind::Eof`] token.
    pub tokens: Vec<Token>,
    /// Comments, in source order.
    pub comments: Vec<Comment>,
    /// Lexical diagnostics, in emission order.
    pub diagnostics: Vec<Diagnostic>,
}

/// Lexes `source` for the given version (spec §2). Lexing never stops on errors.
pub fn lex(source: &str, version: Version) -> Lexed {
    let mut lexer = Lexer {
        src: source,
        // A byte order mark at the very start is skipped (spec §2.1).
        pos: if source.starts_with('\u{FEFF}') { 3 } else { 0 },
        version,
        comments: Vec::new(),
        diags: Vec::new(),
    };
    let mut tokens = Vec::new();
    while lexer.lex_one(&mut tokens) {}
    tokens.push(Token {
        kind: TokenKind::Eof,
        text: String::new(),
        span: Span::empty(source.len()),
        synthetic: false,
    });
    Lexed {
        tokens,
        comments: lexer.comments,
        diagnostics: lexer.diags,
    }
}

/// Identifier characters (spec §2.3 rule 1).
pub(crate) fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || c == '_'
        || matches!(c, '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{DD}' | '\u{E0}'..='\u{F6}' | '\u{F8}'..='\u{FD}' | '\u{FF}' | '\u{152}' | '\u{153}')
}

/// Whitespace characters (spec §2.1 rule 1).
fn is_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n' | '\u{A0}')
}

struct Lexer<'s> {
    src: &'s str,
    pos: usize,
    version: Version,
    comments: Vec<Comment>,
    diags: Vec<Diagnostic>,
}

/// One piece of an interpolated string.
enum Piece {
    /// Raw text between quotes / interpolations, with its byte range.
    Chunk(usize, usize),
    /// An embedded expression: span of `${`, tokens, span of `}`.
    Expr(Span, Vec<Token>, Span),
}

impl<'s> Lexer<'s> {
    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.src
            .get(self.pos + offset..)
            .and_then(|s| s.chars().next())
    }

    fn starts_with(&self, s: &str) -> bool {
        self.src[self.pos..].starts_with(s)
    }

    fn push(&self, out: &mut Vec<Token>, kind: TokenKind, start: usize, end: usize) {
        out.push(Token {
            kind,
            text: self.src[start..end].to_string(),
            span: Span::new(start, end),
            synthetic: false,
        });
    }

    fn error(&mut self, code: ErrorCode, span: Span) {
        self.diags.push(Diagnostic::error(code, span));
    }

    /// Skips whitespace and comments. Returns `false` at end of input.
    fn skip_trivia(&mut self) -> bool {
        loop {
            let Some(c) = self.peek() else { return false };
            if is_whitespace(c) {
                self.pos += c.len_utf8();
            } else if self.starts_with("//") {
                let start = self.pos;
                let end = self.src[start..]
                    .find('\n')
                    .map_or(self.src.len(), |i| start + i);
                self.comments.push(Comment {
                    kind: CommentKind::Line,
                    span: Span::new(start, end),
                });
                self.pos = (end + 1).min(self.src.len());
            } else if self.starts_with("/*") {
                // Spec §2.2 rule 2: an unterminated block comment silently eats the rest.
                let start = self.pos;
                let end = if !self.version.at_least(2) && self.src[start + 2..].starts_with('/') {
                    // Spec §2.2 rule 3: in v1, `/*/` is a complete comment.
                    start + 3
                } else {
                    self.src[start + 2..]
                        .find("*/")
                        .map_or(self.src.len(), |i| start + 2 + i + 2)
                };
                self.comments.push(Comment {
                    kind: CommentKind::Block,
                    span: Span::new(start, end),
                });
                self.pos = end;
            } else {
                return true;
            }
        }
    }

    /// Lexes one token (or reports one invalid character) after skipping trivia. Returns `false`
    /// at end of input.
    fn lex_one(&mut self, out: &mut Vec<Token>) -> bool {
        if !self.skip_trivia() {
            return false;
        }
        let start = self.pos;
        let c = self.peek().unwrap_or('\0');
        if c.is_ascii_alphabetic() || c == '_' {
            self.lex_word(out);
        } else if c.is_ascii_digit() {
            self.lex_number(out);
        } else if c == '"' || c == '\'' {
            self.lex_string(out, c);
        } else if self.lex_operator(out) {
        } else if let Some(kind) = punctuation(c) {
            self.pos += 1;
            self.push(out, kind, start, self.pos);
        } else if c == '∞' || c == 'π' {
            self.pos += c.len_utf8();
            let kind = if c == '∞' {
                TokenKind::Infinity
            } else {
                TokenKind::Pi
            };
            self.push(out, kind, start, self.pos);
        } else if is_ident_char(c) {
            self.lex_word(out);
        } else {
            // Spec §2: INVALID_CHAR at the current position, skip one code unit. A non-BMP
            // character is two UTF-16 units, hence two errors (spec §1.1).
            self.pos += c.len_utf8();
            for _ in 0..c.len_utf16() {
                self.error(ErrorCode::InvalidChar, Span::empty(start));
            }
        }
        true
    }

    fn lex_word(&mut self, out: &mut Vec<Token>) {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if !is_ident_char(c) {
                break;
            }
            self.pos += c.len_utf8();
        }
        let word = &self.src[start..self.pos];
        let found = if self.version.at_least(3) {
            // v3+: case-sensitive lookup (spec §2.4 rule 1).
            KEYWORDS
                .iter()
                .find(|(w, since, _)| *w == word && self.version.at_least(*since))
        } else {
            // Legacy §1.1.2: v1–2 look the lower-cased word up and keep the original spelling;
            // `class` is a keyword only when spelled exactly `class`.
            let lower = word.to_lowercase();
            KEYWORDS.iter().find(|(w, since, _)| {
                *w == lower && self.version.at_least(*since) && (*w != "class" || word == "class")
            })
        };
        match found {
            Some((_, _, KeywordLex::Kw(kw))) => {
                self.push(out, TokenKind::Keyword(*kw), start, self.pos)
            }
            // `and` / `or` are re-spelled `&&` / `||` whatever their case. Spec §0.2 rule 2 /
            // oracle (every version): the reference derives a token's start from its text
            // length, so a re-spelled `and` covers only its last two characters.
            Some((_, _, KeywordLex::Op(text @ ("&&" | "||")))) => out.push(Token {
                kind: TokenKind::Operator,
                text: (*text).to_string(),
                span: Span::new(self.pos - text.len(), self.pos),
                synthetic: false,
            }),
            // `xor` / `instanceof` keep their spelling: in v1–2 an upper-case `XOR` is an
            // operator token whose text maps to no operator (legacy §1.1.3).
            Some((_, _, KeywordLex::Op(_))) => self.push(out, TokenKind::Operator, start, self.pos),
            None => self.push(out, TokenKind::Ident, start, self.pos),
        }
    }

    fn lex_number(&mut self, out: &mut Vec<Token>) {
        let start = self.pos;
        let mut seen_dot = false;
        while let Some(c) = self.peek() {
            if is_ident_char(c) {
                self.pos += c.len_utf8();
            } else if (c == '+' || c == '-')
                && matches!(self.src[..self.pos].chars().last(), Some('e' | 'p'))
            {
                self.pos += 1;
            } else if c == '.' && self.peek_at(1) != Some('.') {
                if seen_dot {
                    // Spec §2.5 rule 4: a second dot ends the token with INVALID_CHAR on it.
                    self.error(ErrorCode::InvalidChar, Span::new(self.pos, self.pos + 1));
                    break;
                }
                seen_dot = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        self.push(out, TokenKind::Number, start, self.pos);
    }

    fn lex_operator(&mut self, out: &mut Vec<Token>) -> bool {
        let start = self.pos;
        let rest = &self.src[start..];
        let c = rest.as_bytes()[0];
        let candidates: &[&str] = match c {
            b':' => &[":"],
            b'~' => &["~"],
            b'@' => &["@"],
            b'&' => &["&&", "&=", "&"],
            b'|' => &["||", "|=", "|"],
            b'+' => &["++", "+=", "+"],
            b'-' => &["->", "--", "-=", "-"],
            b'*' => &["**=", "**", "*=", "*"],
            b'/' => &["/=", "/"],
            b'\\' => &["\\=", "\\"],
            b'%' => &["%=", "%"],
            b'=' => &["=>", "===", "==", "="],
            b'!' => &["!==", "!=", "!"],
            b'<' => &["<<<=", "<<<", "<<=", "<<", "<=", "<"],
            b'>' => &[">>>=", ">=", ">"],
            b'^' => &["^=", "^"],
            b'?' => &["??=", "??", "?"],
            b'.' => &["..", "."],
            _ => return false,
        };
        let Some(text) = candidates.iter().find(|t| rest.starts_with(**t)) else {
            return false;
        };
        if *text == "." && !self.version.at_least(2) {
            // Legacy §1.1.5: no `.` token in v1 (the caller reports INVALID_CHAR).
            return false;
        }
        self.pos += text.len();
        let kind = match *text {
            "->" | "=>" => TokenKind::Arrow,
            ".." => TokenKind::DotDot,
            "." => TokenKind::Dot,
            _ => TokenKind::Operator,
        };
        self.push(out, kind, start, self.pos);
        true
    }

    fn lex_string(&mut self, out: &mut Vec<Token>, quote: char) {
        let start = self.pos;
        self.pos += 1;
        let interpolate = quote == '"' && self.version.at_least(5);
        let mut pieces: Vec<Piece> = Vec::new();
        let mut chunk_start = self.pos;
        let mut escaped = false;
        loop {
            let Some(c) = self.peek() else {
                // Spec §2.6 rule 3: STRING_NOT_CLOSED at EOF, then INVALID_CHAR there.
                let eof = Span::empty(self.src.len());
                self.error(ErrorCode::StringNotClosed, eof);
                self.error(ErrorCode::InvalidChar, eof);
                pieces.push(Piece::Chunk(chunk_start, self.pos));
                self.emit_string(out, start, self.pos, pieces);
                return;
            };
            if escaped {
                escaped = false;
                self.pos += c.len_utf8();
                continue;
            }
            if c == '\\' {
                escaped = true;
                self.pos += 1;
                continue;
            }
            if c == quote {
                pieces.push(Piece::Chunk(chunk_start, self.pos));
                self.pos += 1;
                self.emit_string(out, start, self.pos, pieces);
                return;
            }
            if interpolate && c == '$' && self.peek_at(1) == Some('{') {
                pieces.push(Piece::Chunk(chunk_start, self.pos));
                let open = Span::new(self.pos, self.pos + 2);
                self.pos += 2;
                let diag_mark = self.diags.len();
                let mut inner = Vec::new();
                let mut depth = 0usize;
                let closed = loop {
                    if !self.skip_trivia() {
                        break None;
                    }
                    if depth == 0 && self.peek() == Some('}') {
                        let close = Span::new(self.pos, self.pos + 1);
                        self.pos += 1;
                        break Some(close);
                    }
                    let before = inner.len();
                    self.lex_one(&mut inner);
                    for t in &inner[before..] {
                        match t.kind {
                            TokenKind::LBrace => depth += 1,
                            TokenKind::RBrace => depth = depth.saturating_sub(1),
                            _ => {}
                        }
                    }
                };
                match closed {
                    Some(close) => {
                        if inner.is_empty() {
                            // Spec §2.6: `${}` → VALUE_EXPECTED from `$` to `}`, nothing emitted.
                            self.error(ErrorCode::ValueExpected, open.to(close));
                        } else {
                            pieces.push(Piece::Expr(open, inner, close));
                        }
                        chunk_start = self.pos;
                    }
                    None => {
                        // Spec §2.6: an unclosed `${` → STRING_NOT_CLOSED on `${`, reported
                        // before the errors of the embedded expression.
                        self.diags.insert(
                            diag_mark,
                            Diagnostic::error(ErrorCode::StringNotClosed, open),
                        );
                        let eof = Span::empty(self.src.len());
                        pieces.push(Piece::Expr(open, inner, eof));
                        self.emit_string(out, start, self.pos, pieces);
                        return;
                    }
                }
                continue;
            }
            self.pos += c.len_utf8();
        }
    }

    /// Emits a string literal, or the `( "c0" + ( e ) + "c1" … )` sequence of an interpolated
    /// string (spec §2.6, v5).
    fn emit_string(&self, out: &mut Vec<Token>, start: usize, end: usize, pieces: Vec<Piece>) {
        let has_expr = pieces.iter().any(|p| matches!(p, Piece::Expr(..)));
        if !has_expr {
            self.push(out, TokenKind::Str, start, end);
            return;
        }
        let synth = |kind: TokenKind, text: &str, span: Span| Token {
            kind,
            text: text.to_string(),
            span,
            synthetic: true,
        };
        let chunk = |s: usize, e: usize, first: bool| {
            // The first chunk includes the opening quote; others are re-quoted.
            let span = if first {
                Span::new(start, e)
            } else {
                Span::new(s, e)
            };
            Token {
                kind: TokenKind::Str,
                text: format!("\"{}\"", &self.src[s..e]),
                span,
                synthetic: true,
            }
        };
        out.push(synth(TokenKind::LParen, "(", Span::empty(start)));
        let mut first = true;
        for piece in pieces {
            match piece {
                Piece::Chunk(s, e) => {
                    if first {
                        out.push(chunk(s, e, true));
                    } else if e > s {
                        out.push(synth(TokenKind::Operator, "+", Span::empty(s)));
                        out.push(chunk(s, e, false));
                    }
                }
                Piece::Expr(open, tokens, close) => {
                    if first {
                        out.push(chunk(start + 1, start + 1, true));
                    }
                    out.push(synth(
                        TokenKind::Operator,
                        "+",
                        Span::empty(open.start as usize),
                    ));
                    out.push(synth(TokenKind::LParen, "(", open));
                    out.extend(tokens);
                    out.push(synth(TokenKind::RParen, ")", close));
                }
            }
            first = false;
        }
        out.push(synth(TokenKind::RParen, ")", Span::empty(end)));
    }
}

fn punctuation(c: char) -> Option<TokenKind> {
    Some(match c {
        '(' => TokenKind::LParen,
        ')' => TokenKind::RParen,
        '[' => TokenKind::LBracket,
        ']' => TokenKind::RBracket,
        '{' => TokenKind::LBrace,
        '}' => TokenKind::RBrace,
        ',' => TokenKind::Comma,
        ';' => TokenKind::Semi,
        _ => return None,
    })
}

/// Decodes the raw text of a string token (quotes included) into its value (spec §2.6).
pub(crate) fn decode_string(raw: &str, version: Version) -> String {
    let mut chars = raw.chars();
    let quote = chars.next();
    let inner: &str = if raw.len() >= 2 && raw.ends_with(quote.unwrap_or('"')) && raw.len() > 1 {
        &raw[1..raw.len() - 1]
    } else {
        &raw[quote.map_or(0, char::len_utf8)..]
    };
    let double = quote == Some('"');
    let mut out = String::with_capacity(inner.len());
    let mut it = inner.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.peek().copied() {
            Some('n') => {
                it.next();
                out.push('\n');
            }
            Some('t') => {
                it.next();
                out.push('\t');
            }
            // Legacy §1.1.6: v1 decodes only `\n` and `\t`.
            Some('"') if version.at_least(2) => {
                it.next();
                out.push('"');
            }
            Some('$') if double && version.at_least(5) => {
                it.next();
                out.push('$');
            }
            Some('\\') if version.at_least(2) => {
                it.next();
                out.push('\\');
            }
            // Any other `\x`: the backslash is kept and `x` is processed normally.
            _ => out.push('\\'),
        }
    }
    out
}
