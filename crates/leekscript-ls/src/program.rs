//! An analysed program: a root file, the files it includes, its diagnostics and its index.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use leekscript_analysis::Analysis;
use leekscript_host::HostManifest;
use leekscript_syntax::ast::Program as Ast;
use leekscript_syntax::{
    Diagnostic, ParseOptions, Severity, Span, Version, parse_with_includes, resolve_relative,
};

use crate::doxygen::{self, Doc};
use crate::index::Index;
use crate::lines::LineMap;

/// One file of a program.
#[derive(Debug, Clone)]
pub struct File {
    /// Path on disk.
    pub path: PathBuf,
    /// Offset of its first byte in the combined text.
    pub start: usize,
    /// Its text.
    pub text: String,
    /// Line index of the text.
    pub lines: LineMap,
}

/// A diagnostic located in one file of a program.
#[derive(Debug, Clone)]
pub struct FileDiagnostic {
    /// Index of the file in [`Analysed::files`].
    pub file: usize,
    /// Byte range in that file.
    pub start: usize,
    /// End of the byte range.
    pub end: usize,
    /// The diagnostic.
    pub diagnostic: Diagnostic,
    /// Its text, when it is not the code's (an lsx compiler error).
    pub message: Option<String>,
}

/// What a program is analysed with.
#[derive(Debug, Clone, Copy)]
pub struct Options<'a> {
    /// Default version (pragmas override it).
    pub version: Version,
    /// Default strict mode (a pragma can turn it on).
    pub strict: bool,
    /// Host manifest.
    pub manifest: Option<&'a HostManifest>,
    /// Flow narrowing ([`leekscript_analysis::analyze_flow`]) instead of the reference
    /// compiler's.
    pub narrowing: bool,
}

/// A program (root file and its includes), parsed, analysed and indexed.
#[derive(Debug)]
pub struct Analysed {
    /// Root file.
    pub root: PathBuf,
    /// Files, root first; spans of the tree and of the index index their concatenation.
    pub files: Vec<File>,
    /// The syntax tree.
    pub ast: Ast,
    /// The analysis.
    pub analysis: Analysis,
    /// The symbol index.
    pub index: Index,
    /// Parse diagnostics, then analysis ones (only when parsing had no error).
    pub diagnostics: Vec<FileDiagnostic>,
    /// Effective version.
    pub version: Version,
    /// Effective strict mode.
    pub strict: bool,
    /// Whether parsing produced an error.
    pub parse_error: bool,
    /// An lsx program (root `.lsx`): the tree and the analysis are those of its LeekScript 4
    /// lowering, spans in the lsx sources.
    pub lsx: bool,
    /// lsx: uses whose call the lowering removed → their declaration (go to definition).
    pub links: Vec<(Span, Span)>,
}

/// Whether `path` is an lsx source.
pub fn is_lsx(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "lsx")
}

impl Analysed {
    /// Parses and analyses the program rooted at `root`. Includes are resolved relative to the
    /// including file inside `project` (a leading `/` starts from `project`), through `read`
    /// (which returns a file's current text, open documents first).
    pub fn new(
        root: &Path,
        project: &Path,
        options: &Options<'_>,
        read: &mut dyn FnMut(&Path) -> Option<String>,
    ) -> Option<Analysed> {
        let root_text = read(root)?;
        let root_name = name_of(project, root);
        let lsx = is_lsx(root);
        let mut resolver = |from: &str, path: &str| -> Option<(String, String)> {
            // As written, else with a `.leek` / `.ls` (`.lsx` first for lsx) extension.
            let name = resolve_relative(from, path);
            crate::graph::include_candidates(&name, from.ends_with(".lsx"))
                .into_iter()
                .find_map(|n| read(&project.join(&n)).map(|text| (n, text)))
        };
        let mut lsx_errors = Vec::new();
        let mut links = Vec::new();
        let parsed = if lsx {
            // The lsx front and the LeekScript 4 lowering (what the deployed build runs).
            let (front, lowered) = leekscript_lsx::compile::check(
                &root_name,
                &root_text,
                &mut resolver,
                &leekscript_lsx::CompileOptions {
                    strict: options.strict,
                    ..leekscript_lsx::CompileOptions::default()
                },
            );
            lsx_errors = front.errors;
            links = front.links;
            let failed = lowered.is_none();
            leekscript_syntax::ParsedProgram {
                parsed: leekscript_syntax::Parsed {
                    program: lowered.unwrap_or(front.program),
                    diagnostics: front.diagnostics,
                    version: if failed { Version::V5 } else { Version::V4 },
                    strict: options.strict,
                },
                sources: front.sources,
            }
        } else {
            parse_with_includes(
                &root_name,
                &root_text,
                &ParseOptions {
                    version: options.version,
                    strict: options.strict,
                    allow_unreleased: true,
                    lsx: false,
                },
                &mut resolver,
            )
        };
        let sources = &parsed.sources;
        let files: Vec<File> = sources
            .files()
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let text = sources.file_text(i).to_string();
                File {
                    path: if i == 0 {
                        root.to_path_buf()
                    } else if f.name == leekscript_lsx::adts::PRELUDE_NAME {
                        crate::lsxview::prelude_path().unwrap_or_else(|| project.join(&f.name))
                    } else {
                        project.join(&f.name)
                    },
                    start: f.start,
                    lines: LineMap::new(&text),
                    text,
                }
            })
            .collect();
        let p = &parsed.parsed;
        let index = options.manifest.map(HostManifest::index);
        let analysis = match (&index, options.narrowing) {
            (h, true) => leekscript_analysis::analyze_flow(p, sources.text(), h.as_ref()),
            (Some(h), false) => leekscript_analysis::analyze_with_host(p, sources.text(), h),
            (None, false) => leekscript_analysis::analyze(p, sources.text()),
        };
        let index = Index::build(&p.program, &analysis);
        let parse_error = p.diagnostics.iter().any(|d| d.severity == Severity::Error);
        let mut all: Vec<&Diagnostic> = p.diagnostics.iter().collect();
        // An lsx program that did not lower is not analysed (its tree is not LeekScript).
        if !parse_error && lsx_errors.is_empty() {
            all.extend(analysis.diagnostics.iter());
        }
        let mut out = Analysed {
            root: root.to_path_buf(),
            diagnostics: Vec::new(),
            version: p.version,
            strict: p.strict,
            parse_error,
            lsx,
            links,
            files,
            analysis: Analysis::default(),
            index,
            ast: Ast {
                statements: Vec::new(),
                comments: Vec::new(),
                pragmas: Vec::new(),
                hoisted: Default::default(),
                span: Span::default(),
            },
        };
        out.diagnostics = all
            .into_iter()
            .map(|d| {
                let (file, start) = out.locate(d.span.start as usize);
                let end = (d.span.end as usize)
                    .saturating_sub(out.files[file].start)
                    .clamp(start, out.files[file].text.len());
                FileDiagnostic {
                    file,
                    start,
                    end,
                    diagnostic: d.clone(),
                    message: None,
                }
            })
            .collect();
        for e in lsx_errors {
            let (file, start) = out.locate(e.span.start as usize);
            let end = (e.span.end as usize)
                .saturating_sub(out.files[file].start)
                .clamp(start, out.files[file].text.len());
            out.diagnostics.push(FileDiagnostic {
                file,
                start,
                end,
                diagnostic: Diagnostic::error(leekscript_syntax::ErrorCode::UnknownError, e.span),
                message: Some(e.message),
            });
        }
        let parsed = parsed.parsed;
        out.ast = parsed.program;
        out.analysis = analysis;
        out.attach_docs();
        Some(out)
    }

    /// Finds the documentation comment of every documentable declaration.
    fn attach_docs(&mut self) {
        let mut comments: Vec<Span> = self.ast.comments.iter().map(|c| c.span).collect();
        comments.sort_by_key(|c| c.start);
        let mut docs = HashMap::new();
        for t in &self.index.targets {
            if docs.contains_key(&t.key) {
                continue;
            }
            let raw = self
                .doc_before(&comments, t.item)
                .or_else(|| self.doc_after(&comments, t.item));
            if let Some(raw) = raw {
                let d = Doc::parse(&raw);
                if !d.is_empty() {
                    docs.insert(t.key, d);
                }
            }
        }
        self.index.docs = docs;
    }

    /// Whether a combined span lies in one file and holds only characters accepted by `ok`.
    fn gap_is(&self, start: u32, end: u32, ok: impl Fn(char) -> bool) -> bool {
        start <= end
            && self.locate(start as usize).0 == self.locate(end as usize).0
            && self.text_of(Span { start, end }).chars().all(ok)
    }

    /// The documentation comment(s) right before a declaration.
    fn doc_before(&self, comments: &[Span], item: Span) -> Option<String> {
        self.leading_doc(comments, item).map(|(_, raw)| raw)
    }

    /// The range of the documentation comment(s) right before a declaration (combined
    /// offsets), for edits that remove the declaration.
    pub fn doc_span(&self, item: Span) -> Option<Span> {
        let mut comments: Vec<Span> = self.ast.comments.iter().map(|c| c.span).collect();
        comments.sort_by_key(|c| c.start);
        self.leading_doc(&comments, item).map(|(s, _)| s)
    }

    /// The documentation comment(s) right before a declaration: their range and text.
    fn leading_doc(&self, comments: &[Span], item: Span) -> Option<(Span, String)> {
        let i = comments.partition_point(|c| c.end <= item.start);
        let last = *comments[..i].last()?;
        if !self.gap_is(last.end, item.start, char::is_whitespace) {
            return None;
        }
        let text = self.text_of(last);
        if !doxygen::is_leading_doc(text) || doxygen::is_file_doc(text) {
            return None;
        }
        if !doxygen::is_line_doc(text) {
            return Some((last, text.to_string()));
        }
        // A run of `///` lines, one per line.
        let mut lines = vec![text];
        let mut next = last;
        for c in comments[..i - 1].iter().rev() {
            let t = self.text_of(*c);
            let newlines = self.text_of(Span {
                start: c.end,
                end: next.start,
            });
            if !doxygen::is_line_doc(t)
                || !self.gap_is(c.end, next.start, char::is_whitespace)
                || newlines.matches('\n').count() != 1
            {
                break;
            }
            lines.push(t);
            next = *c;
        }
        lines.reverse();
        let raw = lines.join("\n");
        let span = Span {
            start: next.start,
            end: last.end,
        };
        (!doxygen::is_file_doc(&raw)).then_some((span, raw))
    }

    /// A `///<` (or `/**<`) comment after a declaration, on the line where it ends.
    fn doc_after(&self, comments: &[Span], item: Span) -> Option<String> {
        let i = comments.partition_point(|c| c.start < item.end);
        let c = *comments.get(i)?;
        let text = self.text_of(c);
        (doxygen::is_trailing_doc(text)
            && self.gap_is(item.end, c.start, |ch| {
                ch == ' ' || ch == '\t' || ch == ';' || ch == ','
            }))
        .then(|| text.to_string())
    }

    /// The file containing a combined offset and the offset inside it.
    pub fn locate(&self, offset: usize) -> (usize, usize) {
        let i = self
            .files
            .iter()
            .rposition(|f| f.start <= offset)
            .unwrap_or(0);
        let f = &self.files[i];
        (i, offset.saturating_sub(f.start).min(f.text.len()))
    }

    /// Index of a file by path.
    pub fn file_index(&self, path: &Path) -> Option<usize> {
        self.files.iter().position(|f| f.path == path)
    }

    /// The combined offset of an offset of file `file`.
    pub fn global_offset(&self, file: usize, offset: usize) -> usize {
        self.files[file].start + offset
    }

    /// File and LSP range of a combined span.
    pub fn span_range(&self, span: Span) -> (usize, lsp_types::Range) {
        let (file, start) = self.locate(span.start as usize);
        let f = &self.files[file];
        let end = (span.end as usize)
            .saturating_sub(f.start)
            .clamp(start, f.text.len());
        (file, f.lines.range(&f.text, start, end))
    }

    /// The source text of a combined span.
    pub fn text_of(&self, span: Span) -> &str {
        let (file, start) = self.locate(span.start as usize);
        let f = &self.files[file];
        let end = (span.end as usize)
            .saturating_sub(f.start)
            .clamp(start, f.text.len());
        f.text.get(start..end).unwrap_or("")
    }
}

/// The include name of `file` inside `project` (`/`-separated, relative).
pub fn name_of(project: &Path, file: &Path) -> String {
    match file.strip_prefix(project) {
        Ok(rel) => rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
        Err(_) => file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}
