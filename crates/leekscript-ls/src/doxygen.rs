//! Doxygen documentation comments: which comment documents a declaration, what its commands
//! say, and how it reads as Markdown.
//!
//! Recognised comments: `/** … */` and `/*! … */` before a declaration, runs of `///` or `//!`
//! lines before it, and `///<`, `//!<`, `/**<`, `/*!<` after it on the same line. Commands start
//! with `@` or `\`. A comment with `@file`, `@defgroup`, `@mainpage` or `@page` documents a file
//! or a group, not the declaration that follows it.

/// A documented parameter (also return values and exceptions).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParamDoc {
    /// Name (several names are kept as written, `a, b`).
    pub name: String,
    /// Direction (`in`, `out`, `in,out`).
    pub dir: Option<String>,
    /// Description (Markdown).
    pub text: String,
}

/// Highlighted paragraphs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Callout {
    /// `@note`.
    Note,
    /// `@warning`.
    Warning,
    /// `@attention`.
    Attention,
    /// `@deprecated`.
    Deprecated,
    /// `@todo`.
    Todo,
    /// `@bug`.
    Bug,
}

impl Callout {
    fn label(self) -> &'static str {
        match self {
            Callout::Note => "Note",
            Callout::Warning => "Warning",
            Callout::Attention => "Attention",
            Callout::Deprecated => "Deprecated",
            Callout::Todo => "To do",
            Callout::Bug => "Bug",
        }
    }
}

/// Contract paragraphs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Condition {
    /// `@pre`.
    Pre,
    /// `@post`.
    Post,
    /// `@invariant`.
    Invariant,
}

impl Condition {
    fn label(self) -> &'static str {
        match self {
            Condition::Pre => "Precondition",
            Condition::Post => "Postcondition",
            Condition::Invariant => "Invariant",
        }
    }
}

/// A parsed documentation comment. Texts are Markdown with the inline commands (`@c`, `@p`,
/// `@b`, `@e`, `@ref`) still in them: [`Doc::render`] converts them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Doc {
    /// `@brief`, else the first paragraph.
    pub brief: String,
    /// The other paragraphs (`@details`, free text, `@code` blocks as fenced code).
    pub details: String,
    /// `@param`.
    pub params: Vec<ParamDoc>,
    /// `@tparam`.
    pub tparams: Vec<ParamDoc>,
    /// `@return` / `@returns` / `@result`.
    pub returns: String,
    /// `@retval`.
    pub retvals: Vec<ParamDoc>,
    /// `@throws` / `@throw` / `@exception`.
    pub throws: Vec<ParamDoc>,
    /// `@pre`, `@post`, `@invariant`, in order.
    pub conditions: Vec<(Condition, String)>,
    /// `@note`, `@warning`, `@attention`, `@deprecated`, `@todo`, `@bug`, in order.
    pub callouts: Vec<(Callout, String)>,
    /// `@see` / `@sa` references.
    pub see: Vec<String>,
    /// `@since`.
    pub since: String,
    /// `@author` / `@authors`.
    pub authors: Vec<String>,
    /// Other commands (`@tune x`, `@pure`): name without `@`, text.
    pub tags: Vec<(String, String)>,
}

/// Commands that document a file or a group: such a comment documents no declaration.
const FILE_COMMANDS: &[&str] = &["file", "defgroup", "mainpage", "page", "addtogroup"];

/// Structural commands, dropped with the rest of their line.
const STRUCTURAL: &[&str] = &[
    "file",
    "defgroup",
    "ingroup",
    "addtogroup",
    "weakgroup",
    "{",
    "}",
    "name",
    "class",
    "struct",
    "fn",
    "var",
    "def",
    "namespace",
    "package",
    "mainpage",
    "page",
    "subpage",
    "section",
    "subsection",
    "internal",
    "endinternal",
    "private",
    "protected",
    "public",
    "static",
    "hideinitializer",
    "showinitializer",
    "nosubgrouping",
    "overload",
];

/// Inline commands: they stay in the text (rendered by [`inline`]).
const INLINE: &[&str] = &["c", "p", "a", "b", "e", "em", "ref", "n", "link", "endlink"];

/// Whether a comment's text (delimiters included) is a documentation comment placed before a
/// declaration.
pub fn is_leading_doc(text: &str) -> bool {
    (text.starts_with("/**") && !text.starts_with("/**/") && !text.starts_with("/**<"))
        || (text.starts_with("/*!") && !text.starts_with("/*!<"))
        || is_line_doc(text)
}

/// Whether a comment is a leading `///` or `//!` line.
pub fn is_line_doc(text: &str) -> bool {
    (text.starts_with("///") && !text.starts_with("////") && !text.starts_with("///<"))
        || (text.starts_with("//!") && !text.starts_with("//!<"))
}

/// Whether a comment documents the declaration before it (`///<`, `/**<`, …).
pub fn is_trailing_doc(text: &str) -> bool {
    ["///<", "//!<", "/**<", "/*!<"]
        .iter()
        .any(|p| text.starts_with(p))
}

/// Whether a documentation comment documents a file or a group.
pub fn is_file_doc(text: &str) -> bool {
    commands(text).any(|(_, _, name)| FILE_COMMANDS.contains(&name))
}

/// Whether a comment is any kind of documentation comment.
pub fn is_doc(text: &str) -> bool {
    is_leading_doc(text) || is_trailing_doc(text)
}

/// The lines of a documentation comment without its delimiters and leading `*`.
fn content_lines(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for piece in split_comments(raw) {
        if let Some(body) = piece
            .strip_prefix("/**")
            .or_else(|| piece.strip_prefix("/*!"))
            .or_else(|| piece.strip_prefix("/*"))
        {
            let body = body.strip_prefix('<').unwrap_or(body);
            let body = body.strip_suffix("*/").unwrap_or(body);
            let lines: Vec<&str> = body.lines().collect();
            // Lines without a leading `*` keep their source indentation: remove the common part.
            let indent = lines
                .iter()
                .skip(1)
                .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('*'))
                .map(|l| l.len() - l.trim_start().len())
                .min()
                .unwrap_or(0);
            for (i, l) in lines.iter().enumerate() {
                let t = l.trim_start();
                let line = if let Some(rest) = t.strip_prefix('*') {
                    if t.starts_with("*/") {
                        ""
                    } else {
                        rest.strip_prefix(' ').unwrap_or(rest)
                    }
                } else if i == 0 {
                    t
                } else {
                    l.get(indent..).unwrap_or(t)
                };
                out.push(line.trim_end().to_string());
            }
        } else {
            let body = piece
                .strip_prefix("///")
                .or_else(|| piece.strip_prefix("//!"))
                .or_else(|| piece.strip_prefix("//"))
                .unwrap_or(piece);
            let body = body.strip_prefix('<').unwrap_or(body);
            out.push(
                body.strip_prefix(' ')
                    .unwrap_or(body)
                    .trim_end()
                    .to_string(),
            );
        }
    }
    while out.first().is_some_and(|l| l.trim().is_empty()) {
        out.remove(0);
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    out
}

/// The comments of a run of line comments joined by newlines (a block comment is one piece).
fn split_comments(raw: &str) -> Vec<&str> {
    if raw.starts_with("/*") {
        vec![raw]
    } else {
        raw.lines().map(str::trim).collect()
    }
}

/// A command at the start of a trimmed line: its name and the rest of the line.
fn line_command(t: &str) -> Option<(&str, &str)> {
    let rest = t.strip_prefix('@').or_else(|| t.strip_prefix('\\'))?;
    let len = if rest.starts_with(['{', '}']) {
        1
    } else {
        rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len())
    };
    if len == 0 {
        return None;
    }
    let (name, after) = rest.split_at(len);
    Some((name, after))
}

/// Where the text of a line goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Implicit,
    Brief,
    Details,
    Param(usize),
    TParam(usize),
    Return,
    RetVal(usize),
    Throws(usize),
    Condition(usize),
    Callout(usize),
    See,
    Since,
    Author(usize),
    Tag(usize),
    Ignore,
}

fn push_line(buf: &mut String, line: &str) {
    if !buf.is_empty() && !buf.ends_with('\n') {
        buf.push('\n');
    }
    buf.push_str(line);
}

fn split_word(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    match s.find(char::is_whitespace) {
        Some(i) => (&s[..i], s[i..].trim_start()),
        None => (s, ""),
    }
}

impl Doc {
    /// Parses a documentation comment (delimiters included; a run of line comments joined by
    /// newlines).
    pub fn parse(raw: &str) -> Doc {
        let mut d = Doc::default();
        let mut implicit = String::new();
        let mut target = Target::Implicit;
        // Open `@code` block: its fence, the indentation of its command, its lines.
        let mut code: Option<(String, usize, Vec<String>)> = None;
        let mut had_brief = false;
        for line in content_lines(raw) {
            let t = line.trim();
            if let Some((fence, indent, lines)) = &mut code {
                let end =
                    line_command(t).is_some_and(|(c, _)| c == "endcode" || c == "endverbatim");
                if !end {
                    let cut = line.len() - line.trim_start().len();
                    lines.push(line[cut.min(*indent)..].to_string());
                    continue;
                }
                let block = format!("{fence}\n{}\n```", lines.join("\n"));
                let buf = if target == Target::Implicit {
                    &mut implicit
                } else {
                    &mut d.details
                };
                if !buf.is_empty() {
                    buf.push_str("\n\n");
                }
                buf.push_str(&block);
                buf.push_str("\n\n");
                code = None;
                continue;
            }
            if t.is_empty() {
                match target {
                    Target::Implicit => push_paragraph_break(&mut implicit),
                    Target::Details => push_paragraph_break(&mut d.details),
                    _ => target = Target::Details,
                }
                continue;
            }
            if let Some((cmd, rest)) = line_command(t)
                && !INLINE.contains(&cmd)
            {
                let rest = rest.trim();
                target = match cmd {
                    "brief" | "short" => {
                        had_brief = true;
                        push_line(&mut d.brief, rest);
                        Target::Brief
                    }
                    "details" => {
                        push_paragraph_break(&mut d.details);
                        push_line(&mut d.details, rest);
                        Target::Details
                    }
                    "par" | "paragraph" => {
                        push_paragraph_break(&mut d.details);
                        if !rest.is_empty() {
                            push_line(&mut d.details, &format!("**{rest}**"));
                        }
                        Target::Details
                    }
                    "li" | "arg" => {
                        let buf = if target == Target::Implicit {
                            &mut implicit
                        } else {
                            &mut d.details
                        };
                        push_line(buf, &format!("- {rest}"));
                        if target == Target::Implicit {
                            Target::Implicit
                        } else {
                            Target::Details
                        }
                    }
                    "param" | "tparam" | "retval" | "throws" | "throw" | "exception" => {
                        let (dir, rest) = match rest.strip_prefix('[') {
                            Some(r) => match r.split_once(']') {
                                Some((dir, after)) => (Some(dir.trim().to_string()), after),
                                None => (None, rest),
                            },
                            None => (None, rest),
                        };
                        let (name, text) = split_word(rest);
                        // `@param a, b text`: names separated by commas.
                        let (mut name, mut text) = (name.to_string(), text.to_string());
                        while name.ends_with(',') {
                            let (n, t) = split_word(&text);
                            name.push(' ');
                            name.push_str(n);
                            text = t.to_string();
                        }
                        let p = ParamDoc { name, dir, text };
                        match cmd {
                            "param" => {
                                d.params.push(p);
                                Target::Param(d.params.len() - 1)
                            }
                            "tparam" => {
                                d.tparams.push(p);
                                Target::TParam(d.tparams.len() - 1)
                            }
                            "retval" => {
                                d.retvals.push(p);
                                Target::RetVal(d.retvals.len() - 1)
                            }
                            _ => {
                                d.throws.push(p);
                                Target::Throws(d.throws.len() - 1)
                            }
                        }
                    }
                    "return" | "returns" | "result" => {
                        push_line(&mut d.returns, rest);
                        Target::Return
                    }
                    "pre" | "post" | "invariant" => {
                        let c = match cmd {
                            "pre" => Condition::Pre,
                            "post" => Condition::Post,
                            _ => Condition::Invariant,
                        };
                        d.conditions.push((c, rest.to_string()));
                        Target::Condition(d.conditions.len() - 1)
                    }
                    "note" | "remark" | "remarks" | "warning" | "attention" | "important"
                    | "deprecated" | "todo" | "bug" => {
                        let c = match cmd {
                            "warning" => Callout::Warning,
                            "attention" | "important" => Callout::Attention,
                            "deprecated" => Callout::Deprecated,
                            "todo" => Callout::Todo,
                            "bug" => Callout::Bug,
                            _ => Callout::Note,
                        };
                        d.callouts.push((c, rest.to_string()));
                        Target::Callout(d.callouts.len() - 1)
                    }
                    "see" | "sa" => {
                        d.see.extend(split_refs(rest));
                        Target::See
                    }
                    "since" => {
                        push_line(&mut d.since, rest);
                        Target::Since
                    }
                    "author" | "authors" => {
                        d.authors.push(rest.to_string());
                        Target::Author(d.authors.len() - 1)
                    }
                    "code" | "verbatim" => {
                        let lang = rest
                            .strip_prefix("{.")
                            .or_else(|| rest.strip_prefix('{'))
                            .and_then(|r| r.split_once('}'))
                            .map(|(l, _)| l.trim());
                        let fence = match (cmd, lang) {
                            ("verbatim", _) => "```text".to_string(),
                            (_, Some(l)) if !l.is_empty() => format!("```{l}"),
                            _ => "```leekscript".to_string(),
                        };
                        let indent = line.len() - line.trim_start().len();
                        code = Some((fence, indent, Vec::new()));
                        if matches!(target, Target::Implicit) {
                            Target::Implicit
                        } else {
                            Target::Details
                        }
                    }
                    "endcode" | "endverbatim" => target,
                    c if STRUCTURAL.contains(&c) => Target::Ignore,
                    _ => {
                        d.tags.push((cmd.to_string(), rest.to_string()));
                        Target::Tag(d.tags.len() - 1)
                    }
                };
                continue;
            }
            // Plain text.
            let buf = match target {
                Target::Implicit => &mut implicit,
                Target::Brief => &mut d.brief,
                Target::Details => &mut d.details,
                Target::Param(i) => &mut d.params[i].text,
                Target::TParam(i) => &mut d.tparams[i].text,
                Target::Return => &mut d.returns,
                Target::RetVal(i) => &mut d.retvals[i].text,
                Target::Throws(i) => &mut d.throws[i].text,
                Target::Condition(i) => &mut d.conditions[i].1,
                Target::Callout(i) => &mut d.callouts[i].1,
                Target::See => {
                    d.see.extend(split_refs(t));
                    continue;
                }
                Target::Since => &mut d.since,
                Target::Author(i) => &mut d.authors[i],
                Target::Tag(i) => &mut d.tags[i].1,
                Target::Ignore => continue,
            };
            push_line(buf, t);
        }
        if let Some((fence, _, lines)) = code {
            // Unterminated `@code`: keep what it holds.
            push_paragraph_break(&mut d.details);
            d.details
                .push_str(&format!("{fence}\n{}\n```", lines.join("\n")));
        }
        let implicit = implicit.trim().to_string();
        if !had_brief && !implicit.starts_with("```") {
            let (first, rest) = match implicit.split_once("\n\n") {
                Some((a, b)) => (a.trim().to_string(), b.trim().to_string()),
                None => (implicit, String::new()),
            };
            d.brief = first;
            d.details = join_paragraphs(&rest, &d.details);
        } else {
            d.details = join_paragraphs(&implicit, &d.details);
        }
        d.brief = d.brief.trim().to_string();
        d.details = d.details.trim().to_string();
        d
    }

    /// The description of a parameter.
    pub fn param(&self, name: &str) -> Option<&ParamDoc> {
        self.params.iter().find(|p| {
            p.name == name
                || p.name
                    .split([',', ' '])
                    .any(|n| n.trim() == name && !n.is_empty())
        })
    }

    /// Whether the comment says nothing.
    pub fn is_empty(&self) -> bool {
        *self == Doc::default()
    }

    /// The brief description, as Markdown.
    pub fn brief_markdown(&self, link: &dyn Fn(&str) -> Option<String>) -> String {
        inline(&self.brief, link)
    }

    /// Everything but the parameters (for signature help, which shows them one by one).
    pub fn summary_markdown(&self, link: &dyn Fn(&str) -> Option<String>) -> String {
        self.markdown(link, false)
    }

    /// The whole comment as Markdown: brief, details, parameters, result, contracts, callouts,
    /// references. `link` gives the URI of a referenced name, when it is known.
    pub fn render(&self, link: &dyn Fn(&str) -> Option<String>) -> String {
        self.markdown(link, true)
    }

    fn markdown(&self, link: &dyn Fn(&str) -> Option<String>, params: bool) -> String {
        let mut parts: Vec<String> = Vec::new();
        let il = |s: &str| inline(s, link);
        if !self.brief.is_empty() {
            parts.push(il(&self.brief));
        }
        if !self.details.is_empty() {
            parts.push(il(&self.details));
        }
        let list = |title: &str, items: &[ParamDoc]| -> Option<String> {
            if items.is_empty() {
                return None;
            }
            let mut s = format!("**{title}**");
            for p in items {
                s.push_str(&format!("\n- `{}`", p.name));
                if let Some(d) = &p.dir {
                    s.push_str(&format!(" *({d})*"));
                }
                if !p.text.is_empty() {
                    s.push_str(&format!(" — {}", indent_continuation(&il(&p.text), "  ")));
                }
            }
            Some(s)
        };
        if params {
            parts.extend(list("Parameters", &self.params));
            parts.extend(list("Type parameters", &self.tparams));
        }
        if !self.returns.is_empty() {
            parts.push(format!("**Returns** {}", il(&self.returns)));
        }
        parts.extend(list("Return values", &self.retvals));
        parts.extend(list("Throws", &self.throws));
        for (c, text) in &self.conditions {
            parts.push(format!("**{}:** {}", c.label(), il(text)));
        }
        for (c, text) in &self.callouts {
            let body = il(text);
            let mut s = format!("> **{}:**", c.label());
            if !body.is_empty() {
                s.push(' ');
                s.push_str(&body.replace('\n', "\n> "));
            }
            parts.push(s);
        }
        if !self.since.is_empty() {
            parts.push(format!("**Since:** {}", il(&self.since)));
        }
        if !self.authors.is_empty() {
            parts.push(format!("**Author:** {}", il(&self.authors.join(", "))));
        }
        if !self.see.is_empty() {
            let refs: Vec<String> = self.see.iter().map(|r| reference(r, link)).collect();
            parts.push(format!("**See also:** {}", refs.join(", ")));
        }
        if !self.tags.is_empty() {
            let tags: Vec<String> = self
                .tags
                .iter()
                .map(|(n, t)| {
                    if t.is_empty() {
                        format!("`@{n}`")
                    } else {
                        format!("`@{n}` {}", il(t))
                    }
                })
                .collect();
            parts.push(tags.join("  \n"));
        }
        parts.join("\n\n")
    }
}

fn push_paragraph_break(buf: &mut String) {
    if !buf.is_empty() && !buf.ends_with("\n\n") {
        buf.push_str(if buf.ends_with('\n') { "\n" } else { "\n\n" });
    }
}

fn join_paragraphs(a: &str, b: &str) -> String {
    match (a.trim().is_empty(), b.trim().is_empty()) {
        (true, _) => b.trim().to_string(),
        (_, true) => a.trim().to_string(),
        _ => format!("{}\n\n{}", a.trim(), b.trim()),
    }
}

fn indent_continuation(s: &str, indent: &str) -> String {
    s.replace('\n', &format!("\n{indent}"))
}

/// The references of a `@see` line (separated by commas or spaces).
fn split_refs(s: &str) -> Vec<String> {
    s.split([',', ' ', '\t'])
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(str::to_string)
        .collect()
}

/// A reference as Markdown: a link when its target is known, else code.
fn reference(r: &str, link: &dyn Fn(&str) -> Option<String>) -> String {
    // Keep `Geo.init()` whole; only a trailing sentence period is dropped.
    let (name, punct) = match r.strip_suffix('.') {
        Some(n) if !n.ends_with('.') => (n, "."),
        _ => (r, ""),
    };
    if name.starts_with("http://") || name.starts_with("https://") {
        return format!("<{name}>{punct}");
    }
    let key = name.trim_end_matches("()");
    match link(key) {
        Some(uri) => format!("[`{name}`]({uri}){punct}"),
        None => format!("`{name}`{punct}"),
    }
}

/// Converts the inline commands of a text (outside fenced code): `@c`/`@p` → code, `@a`/`@e`/
/// `@em` → emphasis, `@b` → bold, `@ref` → link, `@n` → line break, `@@` → `@`.
pub fn inline(text: &str, link: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut fenced = false;
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            out.push_str(line);
            continue;
        }
        if fenced {
            out.push_str(line);
            continue;
        }
        out.push_str(&inline_line(line, link));
    }
    out
}

fn inline_line(line: &str, link: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = line;
    let mut prev: Option<char> = None;
    while let Some(c) = rest.chars().next() {
        let boundary = prev.is_none_or(|p| p.is_whitespace() || "([{,;\"'".contains(p));
        if (c == '@' || c == '\\') && boundary {
            if rest.starts_with("@@") {
                out.push('@');
                rest = &rest[2..];
                prev = Some('@');
                continue;
            }
            if let Some((cmd, after)) = line_command(rest)
                && INLINE.contains(&cmd)
            {
                if cmd == "n" {
                    out.push_str("  \n");
                    rest = after.trim_start();
                    prev = None;
                    continue;
                }
                if cmd == "link" || cmd == "endlink" {
                    rest = after;
                    prev = Some(' ');
                    continue;
                }
                let after = after.trim_start();
                let end = after.find(char::is_whitespace).unwrap_or(after.len());
                let word = &after[..end];
                // Trailing sentence punctuation stays outside the markup.
                let core = word.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
                let tail = &word[core.len()..];
                if core.is_empty() {
                    out.push_str(&rest[..1 + cmd.len()]);
                    rest = &rest[1 + cmd.len()..];
                    prev = Some('x');
                    continue;
                }
                match cmd {
                    "c" | "p" => out.push_str(&format!("`{core}`")),
                    "a" | "e" | "em" => out.push_str(&format!("*{core}*")),
                    "b" => out.push_str(&format!("**{core}**")),
                    _ => out.push_str(&reference(core, link)),
                }
                out.push_str(tail);
                rest = &after[end..];
                prev = tail.chars().last().or(Some('x'));
                continue;
            }
        }
        out.push(c);
        prev = Some(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// The positions of the commands of a documentation comment's text: `(offset of the command,
/// length with its `@`, name)`. Commands start a line (after `*` and blanks) or follow a blank.
pub fn commands(text: &str) -> impl Iterator<Item = (usize, usize, &str)> {
    let b = text.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < b.len() {
            let c = b[i];
            let start = i;
            i += 1;
            if c != b'@' && c != b'\\' {
                continue;
            }
            let before = if start == 0 { b' ' } else { b[start - 1] };
            if !(before.is_ascii_whitespace() || before == b'*' || before == b'/' || before == b'!')
            {
                continue;
            }
            if let Some((name, _)) = line_command(&text[start..]) {
                // `\n` inside a line is an escape more often than the command: only `@n` counts.
                if c == b'\\' && !is_known(name) {
                    continue;
                }
                i = start + 1 + name.len();
                return Some((start, 1 + name.len(), name));
            }
        }
        None
    })
}

fn is_known(name: &str) -> bool {
    STRUCTURAL.contains(&name)
        || INLINE.contains(&name)
        || matches!(
            name,
            "brief"
                | "short"
                | "details"
                | "param"
                | "tparam"
                | "return"
                | "returns"
                | "result"
                | "retval"
                | "throws"
                | "throw"
                | "exception"
                | "pre"
                | "post"
                | "invariant"
                | "note"
                | "warning"
                | "attention"
                | "deprecated"
                | "todo"
                | "bug"
                | "see"
                | "sa"
                | "since"
                | "author"
                | "code"
                | "endcode"
                | "verbatim"
                | "endverbatim"
                | "par"
                | "li"
        )
}

/// Highlighted parts of a documentation comment's text: `(start, end, is_command)`; the word
/// after `@param`, `@tparam`, `@retval`, `@throws` and the inline `@p` / `@a` is a name
/// (`is_command` false).
pub fn highlights(text: &str) -> Vec<(usize, usize, bool)> {
    let mut out = Vec::new();
    for (start, len, name) in commands(text) {
        out.push((start, start + len, true));
        if matches!(
            name,
            "param" | "tparam" | "retval" | "throws" | "throw" | "exception" | "p" | "a"
        ) {
            let mut j = start + len;
            let b = text.as_bytes();
            // `[in,out]` direction.
            if b.get(j) == Some(&b'[')
                && let Some(k) = text[j..].find(']')
            {
                j += k + 1;
            }
            while j < b.len() && (b[j] == b' ' || b[j] == b'\t') {
                j += 1;
            }
            let s = j;
            while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_' || b[j] == b'$') {
                j += 1;
            }
            if j > s {
                out.push((s, j, false));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn parses_commands() {
        let d = Doc::parse(
            "/**
 * @brief Moves a unit,
 *        along a path.
 * @details Long text
 *          on two lines.
 *
 * Second paragraph.
 * @param[in] u the unit
 * @param cells target cells,
 *        never empty
 * @return the cost, or -1
 * @note Cheap.
 * @warning Mutates @p u.
 * @pre Geo.init()
 * @see Geo.reach(), World
 * @tune 3
 * @pure
 * @ingroup core
 * @code
 * var x = move(u, [1]);
 *     debug(x)
 * @endcode
 */",
        );
        assert_eq!(d.brief, "Moves a unit,\nalong a path.");
        assert!(
            d.details
                .starts_with("Long text\non two lines.\n\nSecond paragraph.")
        );
        assert!(
            d.details
                .ends_with("```leekscript\nvar x = move(u, [1]);\n    debug(x)\n```")
        );
        assert_eq!(d.params.len(), 2);
        assert_eq!(d.params[0].dir.as_deref(), Some("in"));
        assert_eq!(d.param("cells").unwrap().text, "target cells,\nnever empty");
        assert_eq!(d.returns, "the cost, or -1");
        assert_eq!(d.callouts.len(), 2);
        assert_eq!(d.conditions, vec![(Condition::Pre, "Geo.init()".into())]);
        assert_eq!(d.see, vec!["Geo.reach()".to_string(), "World".into()]);
        assert_eq!(
            d.tags,
            vec![("tune".into(), "3".into()), ("pure".into(), String::new())]
        );
    }

    #[test]
    fn autobrief_and_line_comments() {
        let d = Doc::parse("/// First paragraph\n/// still.\n///\n/// More.");
        assert_eq!(d.brief, "First paragraph\nstill.");
        assert_eq!(d.details, "More.");
        let d = Doc::parse("///< Number of cells (613).");
        assert_eq!(d.brief, "Number of cells (613).");
        let d = Doc::parse("/** @brief Half-width: x in [-SIDE, SIDE]. */");
        assert_eq!(d.brief, "Half-width: x in [-SIDE, SIDE].");
    }

    #[test]
    fn renders_markdown() {
        let d = Doc::parse(
            "/**\n * @brief Adds @p a and @c b.\n * @param a first\n * @param b second\n * @return the sum\n * @warning Overflows.\n * @see sub, http://x.y\n */",
        );
        let link = |n: &str| (n == "sub").then(|| "file:///s.ls#L3".to_string());
        let md = d.render(&link);
        assert!(md.starts_with("Adds `a` and `b`."), "{md}");
        assert!(
            md.contains("**Parameters**\n- `a` — first\n- `b` — second"),
            "{md}"
        );
        assert!(md.contains("**Returns** the sum"), "{md}");
        assert!(md.contains("> **Warning:** Overflows."), "{md}");
        assert!(
            md.contains("[`sub`](file:///s.ls#L3), <http://x.y>"),
            "{md}"
        );
        assert!(!d.summary_markdown(&none).contains("Parameters"));
    }

    #[test]
    fn classifies_comments() {
        assert!(is_leading_doc("/** x */"));
        assert!(!is_leading_doc("/**/"));
        assert!(!is_leading_doc("/**< x */"));
        assert!(is_trailing_doc("///< x"));
        assert!(is_leading_doc("/// x"));
        assert!(!is_leading_doc("//// x"));
        assert!(is_file_doc("/**\n * @file a.ls\n * @brief x\n */"));
        assert!(!is_file_doc("/** @brief see file a.ls */"));
    }

    #[test]
    fn finds_highlights() {
        let t = "/** @param[in] cell the cell, @c x\n * \\return y; mail a@b.c */";
        let h: Vec<&str> = highlights(t).iter().map(|&(s, e, _)| &t[s..e]).collect();
        assert_eq!(h, ["@param", "cell", "@c", "\\return"]);
    }
}
