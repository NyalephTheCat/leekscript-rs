//! A small Wadler-style document model and its printer.
//!
//! Line breaks have "ensure" semantics: a newline requested at the start of a line only moves
//! the indentation, so separators can be requested freely without producing empty lines; empty
//! lines come only from [`Doc::BlankLine`]. A group is printed flat when it fits in the
//! remaining width (up to the next possible break after it) and contains no forced break.

use crate::config::{Config, IndentStyle};

/// A document.
#[derive(Debug, Clone)]
pub(crate) enum Doc {
    /// Text (a token or a comment; a newline inside forces the enclosing groups to break).
    Text(String),
    /// One space, unless at the start of a line.
    Space,
    /// A space when the group is flat, a newline otherwise.
    Line,
    /// Nothing when the group is flat, a newline otherwise.
    SoftLine,
    /// A newline (none if already at the start of a line).
    HardLine,
    /// A newline and one empty line before the next text.
    BlankLine,
    /// The contents, one level deeper (applies to the lines they start).
    Indent(Vec<Doc>, bool),
    /// The contents, flat when they fit; the flag says a break is forced.
    Group(Vec<Doc>, bool),
}

impl Doc {
    /// Whether the document contains a forced break.
    pub(crate) fn forces_break(&self) -> bool {
        match self {
            Doc::Text(s) => s.contains('\n'),
            Doc::HardLine | Doc::BlankLine => true,
            Doc::Indent(_, f) | Doc::Group(_, f) => *f,
            Doc::Space | Doc::Line | Doc::SoftLine => false,
        }
    }

    /// An indented block.
    pub(crate) fn indent(items: Vec<Doc>) -> Doc {
        let f = items.iter().any(Doc::forces_break);
        Doc::Indent(items, f)
    }

    /// A group.
    pub(crate) fn group(items: Vec<Doc>) -> Doc {
        let f = items.iter().any(Doc::forces_break);
        Doc::Group(items, f)
    }
}

#[derive(Clone, Copy)]
struct Cmd<'d> {
    indent: usize,
    flat: bool,
    doc: &'d Doc,
}

struct Printer<'c> {
    config: &'c Config,
    out: String,
    /// Column of the end of the output (meaningless at the start of a line).
    col: usize,
    at_line_start: bool,
    indent: usize,
    space: bool,
    blank: bool,
}

impl Printer<'_> {
    fn indent_width(&self, levels: usize) -> usize {
        levels * self.config.indent_width
    }

    /// The column the next text would start at.
    fn next_col(&self) -> usize {
        if self.at_line_start {
            self.indent_width(self.indent)
        } else {
            self.col + usize::from(self.space)
        }
    }

    fn newline(&mut self, indent: usize) {
        if !self.at_line_start {
            let trimmed = self.out.trim_end_matches([' ', '\t']).len();
            self.out.truncate(trimmed);
            self.out.push('\n');
            self.at_line_start = true;
        }
        self.indent = indent;
        self.space = false;
    }

    fn text(&mut self, s: &str) {
        if self.at_line_start {
            if self.blank && !self.out.is_empty() && !self.out.ends_with("\n\n") {
                self.out.push('\n');
            }
            self.blank = false;
            match self.config.indent_style {
                IndentStyle::Tabs => self.out.extend(std::iter::repeat_n('\t', self.indent)),
                IndentStyle::Spaces => self
                    .out
                    .extend(std::iter::repeat_n(' ', self.indent_width(self.indent))),
            }
            self.col = self.indent_width(self.indent);
            self.at_line_start = false;
        } else if self.space {
            self.out.push(' ');
            self.col += 1;
        }
        self.space = false;
        self.out.push_str(s);
        match s.rfind('\n') {
            Some(i) => self.col = s[i + 1..].chars().count(),
            None => self.col += s.chars().count(),
        }
    }

    /// Whether `items` printed flat, followed by the rest of the commands, fit on the line.
    fn fits(&self, items: &[Doc], rest: &[Cmd<'_>]) -> bool {
        let mut width = self.config.max_width as isize - self.next_col() as isize;
        let mut stack: Vec<(bool, &Doc)> = items.iter().rev().map(|d| (true, d)).collect();
        let mut rest_index = rest.len();
        // A space requested before the group is already counted by `next_col`.
        let mut pending_space = false;
        loop {
            let (flat, doc) = match stack.pop() {
                Some(x) => x,
                None => {
                    if rest_index == 0 {
                        return true;
                    }
                    rest_index -= 1;
                    (rest[rest_index].flat, rest[rest_index].doc)
                }
            };
            match doc {
                Doc::Text(s) => {
                    let first = s.split('\n').next().unwrap_or("");
                    width -= first.chars().count() as isize + isize::from(pending_space);
                    pending_space = false;
                    if s.contains('\n') {
                        return width >= 0;
                    }
                }
                Doc::Space => pending_space = true,
                Doc::Line => {
                    if flat {
                        pending_space = true;
                    } else {
                        return true;
                    }
                }
                Doc::SoftLine => {
                    if !flat {
                        return true;
                    }
                }
                Doc::HardLine | Doc::BlankLine => return true,
                Doc::Indent(items, _) => stack.extend(items.iter().rev().map(|d| (flat, d))),
                Doc::Group(items, forced) => {
                    let f = flat && !forced;
                    stack.extend(items.iter().rev().map(|d| (f, d)));
                }
            }
            if width < 0 {
                return false;
            }
        }
    }

    fn print(&mut self, doc: &Doc) {
        let mut cmds = vec![Cmd {
            indent: 0,
            flat: false,
            doc,
        }];
        while let Some(Cmd { indent, flat, doc }) = cmds.pop() {
            match doc {
                Doc::Text(s) => {
                    if self.at_line_start {
                        // A line is indented at the level of its first text.
                        self.indent = indent;
                        if self.config.doc_comments && crate::doc_comment::is_doc_block(s) {
                            let prefix = match self.config.indent_style {
                                IndentStyle::Tabs => "\t".repeat(indent),
                                IndentStyle::Spaces => " ".repeat(self.indent_width(indent)),
                            };
                            let column = self.indent_width(indent);
                            let s = crate::doc_comment::format(
                                s,
                                &prefix,
                                column,
                                self.config.max_width,
                            );
                            self.text(&s);
                            continue;
                        }
                    }
                    self.text(s);
                }
                Doc::Space => {
                    if !self.at_line_start {
                        self.space = true;
                    }
                }
                Doc::Line => {
                    if flat {
                        if !self.at_line_start {
                            self.space = true;
                        }
                    } else {
                        self.newline(indent);
                    }
                }
                Doc::SoftLine => {
                    if !flat {
                        self.newline(indent);
                    }
                }
                Doc::HardLine => self.newline(indent),
                Doc::BlankLine => {
                    self.newline(indent);
                    self.blank = true;
                }
                Doc::Indent(items, _) => {
                    cmds.extend(items.iter().rev().map(|d| Cmd {
                        indent: indent + 1,
                        flat,
                        doc: d,
                    }));
                }
                Doc::Group(items, forced) => {
                    let f = flat || (!forced && self.fits(items, &cmds));
                    cmds.extend(items.iter().rev().map(|d| Cmd {
                        indent,
                        flat: f,
                        doc: d,
                    }));
                }
            }
        }
    }
}

/// Prints a document; the result ends with exactly one newline (or is empty).
pub(crate) fn print(doc: &Doc, config: &Config) -> String {
    let mut p = Printer {
        config,
        out: String::new(),
        col: 0,
        at_line_start: true,
        indent: 0,
        space: false,
        blank: false,
    };
    p.print(doc);
    let trimmed = p.out.trim_end().len();
    p.out.truncate(trimmed);
    if !p.out.is_empty() {
        p.out.push('\n');
    }
    p.out
}
