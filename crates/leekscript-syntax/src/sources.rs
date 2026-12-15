//! Programs made of several files: `include` resolution (spec §7.9) and the source map that
//! turns byte offsets of the combined text back into per-file positions.
//!
//! [`parse_with_includes`] loads every file reachable through `include("path")` from the root
//! (resolved by an [`IncludeResolver`]), lays the files out one after the other in a single
//! combined text, and parses them as one program: spans are offsets into that combined text,
//! and [`SourceMap::locate`] maps them back to a file, line and column.

use std::collections::HashMap;

use crate::ast::StmtKind;
use crate::diagnostic::{Diagnostic, ErrorCode};
use crate::lexer::{self, decode_string};
use crate::parser;
use crate::span::{LineCol, LineIndex, Span};
use crate::token::{Keyword, Token, TokenKind};
use crate::version::{ParseOptions, Version};
use crate::{Parsed, Program, pragma};

/// Loads the files named by `include`.
///
/// `from` is the name of the including file and `path` the literal argument of `include`;
/// the resolver returns the included file's canonical name (two includes of the same name
/// load it once) and its source, or `None` when it does not exist (`AI_NOT_EXISTING`).
/// [`resolve_relative`] implements the usual folder-relative resolution of the name.
///
/// Closures `FnMut(&str, &str) -> Option<(String, String)>` implement it.
pub trait IncludeResolver {
    /// Resolves `path` included from the file `from`.
    fn resolve(&mut self, from: &str, path: &str) -> Option<(String, String)>;
}

impl<F: FnMut(&str, &str) -> Option<(String, String)>> IncludeResolver for F {
    fn resolve(&mut self, from: &str, path: &str) -> Option<(String, String)> {
        self(from, path)
    }
}

/// Resolves `path` relative to the folder of the file `from` (spec §7.9 rule 1): a leading `/`
/// starts from the root folder; `.` and `..` segments are folded. Names use `/` separators
/// and never start with `/` (`resolve_relative("a/b", "../c")` is `"c"`).
pub fn resolve_relative(from: &str, path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if !path.starts_with('/') {
        parts.extend(from.split('/').filter(|s| !s.is_empty()));
        parts.pop();
    }
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// One file of a [`SourceMap`].
#[derive(Debug, Clone)]
pub struct SourceFile {
    /// Name (the root's name as given, included files as their resolver named them).
    pub name: String,
    /// Offset of the file's first byte in the combined text.
    pub start: usize,
    /// Offset one past its last byte.
    pub end: usize,
    lines: LineIndex,
}

/// A position in a file of a [`SourceMap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Location {
    /// Index of the file in [`SourceMap::files`].
    pub file: usize,
    /// Line and column inside that file.
    pub pos: LineCol,
}

/// The files of a program laid out in one combined text.
#[derive(Debug, Clone)]
pub struct SourceMap {
    text: String,
    files: Vec<SourceFile>,
    /// The file each resolved `include` / module path loads, by the path token's offset.
    links: HashMap<u32, usize>,
}

impl SourceMap {
    /// A program made of a single file.
    pub fn single(name: &str, text: &str) -> Self {
        let mut m = SourceMap {
            text: String::new(),
            files: Vec::new(),
            links: HashMap::new(),
        };
        m.push(name, text);
        m
    }

    fn push(&mut self, name: &str, text: &str) -> usize {
        if !self.files.is_empty() {
            // Keeps files on separate lines of the combined text.
            self.text.push('\n');
        }
        let start = self.text.len();
        self.text.push_str(text);
        self.files.push(SourceFile {
            name: name.to_string(),
            start,
            end: self.text.len(),
            lines: LineIndex::new(text),
        });
        self.files.len() - 1
    }

    /// The combined text (what spans index).
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The files, root first, then in loading order.
    pub fn files(&self) -> &[SourceFile] {
        &self.files
    }

    /// The file the `include` or module path whose string token starts at `offset` loads.
    pub fn link(&self, offset: u32) -> Option<usize> {
        self.links.get(&offset).copied()
    }

    /// The text of file `i`.
    pub fn file_text(&self, i: usize) -> &str {
        let f = &self.files[i];
        &self.text[f.start..f.end]
    }

    /// The file containing a byte offset of the combined text.
    pub fn file_at(&self, offset: usize) -> usize {
        self.files
            .iter()
            .rposition(|f| f.start <= offset)
            .unwrap_or(0)
    }

    /// File, line and column of a byte offset of the combined text.
    pub fn locate(&self, offset: usize) -> Location {
        let file = self.file_at(offset);
        let f = &self.files[file];
        let local = offset.clamp(f.start, f.end) - f.start;
        let text = self.file_text(file);
        let mut local = local;
        while !text.is_char_boundary(local) {
            local -= 1;
        }
        Location {
            file,
            pos: f.lines.line_col(text, local),
        }
    }

    /// Location of the start of a span.
    pub fn locate_span(&self, span: Span) -> Location {
        self.locate(span.start as usize)
    }
}

/// The result of [`parse_with_includes`].
#[derive(Debug, Clone)]
pub struct ParsedProgram {
    /// The program (the included files' top-level statements spliced at their `include`) and
    /// every diagnostic, spans indexing [`SourceMap::text`].
    pub parsed: Parsed,
    /// The files.
    pub sources: SourceMap,
}

/// Tokens of one loaded file.
pub(crate) struct IncludedFile {
    pub(crate) tokens: Vec<Token>,
    pub(crate) diagnostics: Vec<Diagnostic>,
}

/// Include state of the parser: the loaded files and the target of each `include`.
pub(crate) struct Includes {
    /// Files by index (0 = root, whose tokens the parser starts with).
    pub(crate) files: Vec<IncludedFile>,
    /// Target file of each `include` argument (keyed by the offset of the string token);
    /// `None` when the resolver did not find it.
    pub(crate) targets: HashMap<u32, Option<usize>>,
    /// Files already first-passed / parsed (the root counts as included).
    pub(crate) first_passed: Vec<bool>,
    pub(crate) parsed: Vec<bool>,
}

/// Parses a program made of `root` (named `root_name`) and the files it includes, recursively
/// (spec §7.9): each file is included at most once (the root counts as included); included
/// files are lexed at the root's version, their pragmas are ignored; their first-pass
/// declarations join the program's, and their top-level statements are spliced after the
/// `include` statement. A resolver miss is `AI_NOT_EXISTING`. A fatal error inside an
/// included file is recorded and the including file continues.
pub fn parse_with_includes(
    root_name: &str,
    root: &str,
    options: &ParseOptions,
    resolver: &mut dyn IncludeResolver,
) -> ParsedProgram {
    let max_version = if options.allow_unreleased { 5 } else { 4 };
    let pragmas = pragma::read_pragmas(root, options.version.number(), max_version);
    let version = pragmas
        .version
        .and_then(Version::from_number)
        .unwrap_or(options.version);
    let strict = options.strict || pragmas.strict;

    let mut sources = SourceMap::single(root_name, root);
    let lexed = lexer::lex(root, version);
    let mut comments = lexed.comments;
    let mut files = vec![IncludedFile {
        tokens: lexed.tokens,
        diagnostics: Vec::new(),
    }];
    let mut diagnostics = pragmas.diagnostics;
    diagnostics.extend(lexed.diagnostics);
    let mut targets = HashMap::new();
    if !version.at_least(5) || options.lsx {
        let mut stack = vec![0usize];
        while let Some(i) = stack.pop() {
            let mut found = include_paths(&files[i].tokens, version);
            if options.lsx {
                found.extend(module_paths(&files[i].tokens, version));
            }
            let mut new_files = Vec::new();
            for (key, path) in found {
                let from = sources.files[i].name.clone();
                let target = resolver.resolve(&from, &path).map(|(name, text)| {
                    if let Some(j) = sources.files.iter().position(|f| f.name == name) {
                        return j;
                    }
                    let j = sources.push(&name, &text);
                    let base = sources.files[j].start as u32;
                    let mut lexed = lexer::lex(&text, version);
                    for t in &mut lexed.tokens {
                        t.span = shift(t.span, base);
                    }
                    for d in &mut lexed.diagnostics {
                        d.span = shift(d.span, base);
                    }
                    for c in &mut lexed.comments {
                        c.span = shift(c.span, base);
                    }
                    comments.extend(lexed.comments);
                    files.push(IncludedFile {
                        tokens: lexed.tokens,
                        diagnostics: lexed.diagnostics,
                    });
                    new_files.push(j);
                    j
                });
                targets.insert(key, target);
            }
            // Depth-first, in source order.
            stack.extend(new_files.into_iter().rev());
        }
    }
    sources.links = targets
        .iter()
        .filter_map(|(k, t)| t.map(|t| (*k, t)))
        .collect();
    let n = files.len();
    let root_tokens = std::mem::take(&mut files[0].tokens);
    let includes = Includes {
        files,
        targets,
        first_passed: (0..n).map(|i| i == 0).collect(),
        parsed: (0..n).map(|i| i == 0).collect(),
    };
    let len = sources.text.len();
    let mut parser = parser::Parser::new(&sources.text, root_tokens, version, diagnostics);
    parser.includes = Some(includes);
    parser.lsx = options.lsx;
    let statements = parser.run();
    let program = Program {
        statements,
        comments,
        pragmas: pragmas.pragmas,
        hoisted: std::mem::take(&mut parser.hoisted),
        span: Span::new(0, len),
    };
    let mut diagnostics = std::mem::take(&mut parser.diags);
    drop(parser);
    // v5 modules: an imported file the resolver does not have is `AI_NOT_EXISTING`, reported
    // at its path (lsx: by the parser, in every file, as for includes).
    if version.at_least(5) && !options.lsx {
        for s in &program.statements {
            let (path, span) = match &s.kind {
                StmtKind::Import(i) => (&i.path, i.path_span),
                _ => continue,
            };
            if resolver.resolve(root_name, &path.value).is_none() {
                diagnostics.push(not_existing(&path.value, span));
            }
        }
    }
    ParsedProgram {
        parsed: Parsed {
            program,
            diagnostics,
            version,
            strict,
        },
        sources,
    }
}

fn shift(s: Span, base: u32) -> Span {
    Span {
        start: s.start + base,
        end: s.end + base,
    }
}

/// `include ( "path" )` occurrences anywhere in a token list (the first pass does not track
/// blocks, spec §3.2): key (offset of the string token) and decoded path.
fn include_paths(tokens: &[Token], version: Version) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    for w in tokens.windows(3) {
        if w[0].is_kw(Keyword::Include)
            && w[1].kind == TokenKind::LParen
            && w[2].kind == TokenKind::Str
        {
            out.push((w[2].span.start, decode_string(&w[2].text, version)));
        }
    }
    out
}

/// lsx: the module paths of `import … from "path"` and `export { … } from "path"` (bundled
/// like includes), keyed by the path token's offset.
fn module_paths(tokens: &[Token], version: Version) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    for w in tokens.windows(2) {
        if w[0].is_ident("from") && w[1].kind == TokenKind::Str {
            out.push((w[1].span.start, decode_string(&w[1].text, version)));
        }
    }
    out
}

/// `AI_NOT_EXISTING(path)` spanning `include` … the token after the string.
pub(crate) fn not_existing(path: &str, span: Span) -> Diagnostic {
    Diagnostic::error(ErrorCode::AiNotExisting, span).with_params(vec![path.to_string()])
}
