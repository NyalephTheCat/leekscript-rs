//! Documentation comments (`/** … */`, `/*! … */` over several lines): normalised and
//! rewrapped.
//!
//! * The comment opens with `/**` (or `/*!`) alone on its line, every other line starts with
//!   ` * ` aligned under the opening's first `*`, and it closes with ` */`.
//! * Paragraphs are rewrapped to the line width: plain text, `@command` paragraphs (their
//!   continuation lines aligned under the text after the command, and its name for `@param`,
//!   `@tparam` and `@retval`) and list items (`-`, `+`, `*`, `1.`; under the item's text).
//! * Consecutive `@param` (`@tparam`, `@retval`) lines align their descriptions.
//! * Kept verbatim: `@code` … `@endcode`, `@verbatim` … `@endverbatim`, fenced blocks,
//!   indented blocks, tables, headings, and the commands that take the rest of their line
//!   (`@file`, `@defgroup`, `@ingroup`, `@page`, `@section`, …).
//! * Empty lines: none at the start or end, at most one in a row, and one between the brief
//!   and the details that follow it.
//!
//! Only words move: [`words`] of a comment are the same before and after.

/// Whether `text` (a comment) is a documentation block over several lines.
pub(crate) fn is_doc_block(text: &str) -> bool {
    let doc =
        (text.starts_with("/**") && !text[3..].starts_with(['*', '/'])) || text.starts_with("/*!");
    doc && !text[3..].starts_with('<') && text.ends_with("*/") && text.contains('\n')
}

/// The words of a documentation block (its decoration aside), to check that formatting kept
/// them; `None` for other comments.
pub(crate) fn words(text: &str) -> Option<String> {
    if !is_doc_block(text) {
        return None;
    }
    let lines = body_lines(text);
    Some(
        lines
            .iter()
            .flat_map(|l| l.split_whitespace())
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// The content lines of a block: the comment markers and the ` * ` decoration removed,
/// trailing spaces trimmed.
fn body_lines(text: &str) -> Vec<String> {
    let inner = &text[3..text.len() - 2];
    let raw: Vec<&str> = inner.split('\n').collect();
    // Decorated when most non-empty lines after the first start with `*` (the others are
    // read from their first non-blank character).
    let rest: Vec<&str> = raw[1..]
        .iter()
        .map(|l| l.trim_start())
        .filter(|l| !l.is_empty())
        .collect();
    let starred = rest.iter().filter(|l| l.starts_with('*')).count();
    let decorated = !rest.is_empty() && starred * 2 > rest.len();
    let common = raw[1..]
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let mut out = Vec::new();
    out.push(raw[0].trim().to_string());
    for l in &raw[1..] {
        let line = if decorated {
            let t = l.trim_start();
            let t = t.strip_prefix('*').unwrap_or(t);
            // A closing `**/`.
            let t = if t.trim_end().chars().all(|c| c == '*') {
                ""
            } else {
                t
            };
            t.strip_prefix(' ').unwrap_or(t)
        } else if l.trim().is_empty() {
            ""
        } else {
            &l[common.min(l.len() - l.trim_start().len())..]
        };
        out.push(line.trim_end().to_string());
    }
    while out.first().is_some_and(|l| l.is_empty()) {
        out.remove(0);
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    out
}

/// Commands that do not start a paragraph (inline markup).
const INLINE: &[&str] = &[
    "a", "b", "c", "e", "em", "p", "ref", "n", "link", "endlink", "f", "anchor", "emoji",
];

/// Commands whose argument is the rest of their line: their line is kept as written.
const LINE_COMMANDS: &[&str] = &[
    "file",
    "defgroup",
    "ingroup",
    "addtogroup",
    "weakgroup",
    "page",
    "mainpage",
    "section",
    "subsection",
    "subsubsection",
    "paragraph",
    "name",
    "class",
    "struct",
    "fn",
    "var",
    "def",
    "enum",
    "namespace",
    "example",
    "include",
    "snippet",
    "image",
    "cond",
    "endcond",
    "if",
    "ifnot",
    "else",
    "elseif",
    "endif",
    "dir",
    "headerfile",
    "showinitializer",
    "hideinitializer",
    "{",
    "}",
    "privatesection",
    "publicsection",
    "nosubgrouping",
    "callgraph",
    "callergraph",
];

/// Commands with a name before their text, aligned in runs.
const NAMED: &[&str] = &["param", "tparam", "retval"];

/// The command at the start of `line` (`@name`, `\name`, with `[dir]`): (command, its name).
fn command(line: &str) -> Option<(&str, &str)> {
    let rest = line.strip_prefix(['@', '\\'])?;
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '{' || c == '}'))
        .unwrap_or(rest.len());
    let name = &rest[..end];
    if name.is_empty() || INLINE.contains(&name) {
        return None;
    }
    let mut word_end = end;
    if rest[end..].starts_with('[') {
        word_end = rest[end..].find(']').map_or(end, |i| end + i + 1);
    }
    if rest[word_end..]
        .chars()
        .next()
        .is_some_and(|c| !c.is_whitespace())
    {
        return None;
    }
    Some((&line[..word_end + 1], name))
}

/// A list item marker at the start of `t`: its length with the space after it.
fn list_marker(t: &str) -> Option<usize> {
    for m in ["- ", "+ ", "* ", "-# "] {
        if t.starts_with(m) {
            return Some(m.len());
        }
    }
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    (digits > 0 && t[digits..].starts_with(". ")).then_some(digits + 2)
}

/// Whether a word would start a block (list item, command, heading…) at the start of a line.
fn starts_block(w: &str) -> bool {
    matches!(w, "-" | "+" | "*" | "-#" | ">" | "|")
        || w.starts_with('#')
        || w.starts_with('|')
        || w.starts_with("```")
        || w.starts_with("~~~")
        || command(w).is_some()
        || list_marker(&format!("{w} ")).is_some()
}

/// Verbatim block start: its end marker.
fn verbatim_start(t: &str) -> Option<&'static str> {
    let ends: &[(&str, &str)] = &[
        ("code", "endcode"),
        ("verbatim", "endverbatim"),
        ("dot", "enddot"),
        ("msc", "endmsc"),
        ("startuml", "enduml"),
        ("latexonly", "endlatexonly"),
        ("htmlonly", "endhtmlonly"),
        ("xmlonly", "endxmlonly"),
        ("f[", "f]"),
        ("f{", "f}"),
    ];
    if t.starts_with("```") {
        return Some("```");
    }
    if t.starts_with("~~~") {
        return Some("~~~");
    }
    let rest = t.strip_prefix(['@', '\\'])?;
    ends.iter()
        .find(|(s, _)| {
            rest.starts_with(s)
                && rest[s.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_ascii_alphanumeric())
        })
        .map(|(_, e)| *e)
}

fn ends_verbatim(line: &str, end: &str) -> bool {
    if end == "```" || end == "~~~" {
        return line.trim_start().starts_with(end);
    }
    line.contains(&format!("@{end}")) || line.contains(&format!("\\{end}"))
}

/// A piece of a comment.
#[derive(Debug)]
enum Item {
    Blank,
    Verbatim(String),
    Para {
        /// Spaces before the paragraph's first line.
        indent: usize,
        /// The command or list marker starting it (`""` for plain text).
        lead: String,
        /// The parameter name of `@param`-like commands.
        name: Option<String>,
        /// The base name of the command (`param` for `@param[in]`).
        cmd: Option<String>,
        /// The text, words separated by single spaces.
        text: String,
    },
}

fn parse(lines: &[String]) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::new();
    let mut verbatim: Option<&'static str> = None;
    let mut open = false;
    for line in lines {
        if let Some(end) = verbatim {
            items.push(Item::Verbatim(line.clone()));
            if ends_verbatim(line, end) {
                verbatim = None;
            }
            continue;
        }
        let t = line.trim_start();
        let indent = line.len() - t.len();
        if t.is_empty() {
            if !matches!(items.last(), Some(Item::Blank)) {
                items.push(Item::Blank);
            }
            open = false;
            continue;
        }
        if let Some(end) = verbatim_start(t) {
            items.push(Item::Verbatim(line.clone()));
            let rest = &t[1..];
            if !ends_verbatim(rest, end) || end == "```" || end == "~~~" {
                verbatim = Some(end);
            }
            if (end == "```" || end == "~~~") && t.len() > 3 && t[3..].contains(end) {
                verbatim = None;
            }
            open = false;
            continue;
        }
        if t.starts_with('|') || t.starts_with('#') || t.starts_with('>') || t.starts_with('<') {
            items.push(Item::Verbatim(line.clone()));
            open = false;
            continue;
        }
        if let Some((lead, name)) = command(t) {
            if LINE_COMMANDS.contains(&name) {
                items.push(Item::Verbatim(t.to_string()));
                open = false;
                continue;
            }
            let rest = t[lead.len()..].trim_start();
            let (pname, text) = if NAMED.contains(&name) {
                let mut it = rest.splitn(2, char::is_whitespace);
                let n = it.next().unwrap_or("");
                (
                    (!n.is_empty()).then(|| n.to_string()),
                    it.next().unwrap_or(""),
                )
            } else {
                (None, rest)
            };
            items.push(Item::Para {
                indent: 0,
                lead: lead.to_string(),
                name: pname,
                cmd: Some(name.to_string()),
                text: join(text),
            });
            open = true;
            continue;
        }
        if let Some(m) = list_marker(t) {
            items.push(Item::Para {
                indent,
                lead: t[..m - 1].to_string(),
                name: None,
                cmd: None,
                text: join(&t[m..]),
            });
            open = true;
            continue;
        }
        if open && let Some(Item::Para { text, .. }) = items.last_mut() {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(&join(t));
            continue;
        }
        if indent >= 4 {
            items.push(Item::Verbatim(line.clone()));
            continue;
        }
        items.push(Item::Para {
            indent: 0,
            lead: String::new(),
            name: None,
            cmd: None,
            text: join(t),
        });
        open = true;
    }
    while matches!(items.last(), Some(Item::Blank)) {
        items.pop();
    }
    items
}

fn join(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The words of a paragraph for wrapping: inline code spans and inline commands stay with
/// their argument.
fn tokens(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut glue = false;
    let mut in_code = false;
    for w in text.split(' ').filter(|w| !w.is_empty()) {
        let ticks = w.matches('`').count();
        if (glue || in_code)
            && let Some(last) = out.last_mut()
        {
            last.push(' ');
            last.push_str(w);
        } else {
            out.push(w.to_string());
        }
        if ticks % 2 == 1 {
            in_code = !in_code;
        }
        glue = !in_code
            && w.strip_prefix(['@', '\\'])
                .is_some_and(|c| ["c", "p", "a", "b", "e", "em", "ref"].contains(&c));
    }
    out
}

/// Lays out a paragraph: `first` before the first line's words, `hang` spaces before the
/// others, lines of at most `width` characters where possible.
fn wrap(first: &str, hang: usize, text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = first.to_string();
    let mut cur_len = cur.chars().count();
    let mut empty = true;
    for w in tokens(text) {
        let wl = w.chars().count();
        let fits = cur_len + usize::from(!cur.is_empty() && !cur.ends_with(' ')) + wl <= width;
        if empty || fits || starts_block(&w) {
            if !cur.is_empty() && !cur.ends_with(' ') {
                cur.push(' ');
                cur_len += 1;
            }
            cur.push_str(&w);
            cur_len += wl;
            empty = false;
        } else {
            lines.push(cur);
            cur = " ".repeat(hang);
            cur.push_str(&w);
            cur_len = hang + wl;
        }
    }
    lines.push(cur.trim_end().to_string());
    lines
}

/// Formats a documentation block whose first line starts at column `column`; `prefix` is what
/// precedes its other lines (the indentation).
pub(crate) fn format(text: &str, prefix: &str, column: usize, max_width: usize) -> String {
    let lines = body_lines(text);
    let mut items = parse(&lines);
    // One empty line between the brief and the details after it.
    let first_para = items.iter().position(|i| matches!(i, Item::Para { .. }));
    if let Some(k) = first_para
        && let Item::Para { cmd, .. } = &items[k]
        && matches!(cmd.as_deref(), None | Some("brief" | "short"))
        && let Some(Item::Para {
            cmd: next, lead, ..
        }) = items.get(k + 1)
        && (matches!(next.as_deref(), Some("details")) || (next.is_none() && lead.is_empty()))
    {
        items.insert(k + 1, Item::Blank);
    }
    let width = max_width.saturating_sub(column + 3).max(30);
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < items.len() {
        match &items[i] {
            Item::Blank => out.push(String::new()),
            Item::Verbatim(l) => out.push(l.clone()),
            Item::Para {
                indent,
                lead,
                name,
                cmd,
                text,
            } => {
                // The run of the same named command, aligned.
                let pad = match (cmd, name) {
                    (Some(c), Some(_)) if NAMED.contains(&c.as_str()) => {
                        let mut run = Vec::new();
                        for it in items[..=i].iter().rev() {
                            match it {
                                Item::Para {
                                    cmd: Some(c2),
                                    name: Some(n),
                                    lead: l2,
                                    ..
                                } if c2 == c => {
                                    run.push(l2.chars().count() + 1 + n.chars().count())
                                }
                                _ => break,
                            }
                        }
                        for it in &items[i + 1..] {
                            match it {
                                Item::Para {
                                    cmd: Some(c2),
                                    name: Some(n),
                                    lead: l2,
                                    ..
                                } if c2 == c => {
                                    run.push(l2.chars().count() + 1 + n.chars().count())
                                }
                                _ => break,
                            }
                        }
                        run.into_iter().max()
                    }
                    _ => None,
                };
                let mut head = " ".repeat(*indent);
                head.push_str(lead);
                if let Some(n) = name {
                    head.push(' ');
                    head.push_str(n);
                }
                if let Some(p) = pad {
                    let target = indent + p;
                    while head.chars().count() < target {
                        head.push(' ');
                    }
                }
                let mut hang = if lead.is_empty() {
                    *indent
                } else {
                    head.chars().count() + 1
                };
                if hang > width / 2 {
                    hang = indent + 4;
                }
                if text.is_empty() {
                    out.push(head.trim_end().to_string());
                } else {
                    if !head.is_empty() {
                        head.push(' ');
                    }
                    out.extend(wrap(&head, hang, text, width));
                }
            }
        }
        i += 1;
    }
    let mut s = text[..3].to_string();
    for l in out {
        s.push('\n');
        s.push_str(prefix);
        if l.is_empty() {
            s.push_str(" *");
        } else {
            s.push_str(" * ");
            s.push_str(&l);
        }
    }
    s.push('\n');
    s.push_str(prefix);
    s.push_str(" */");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(text: &str) -> String {
        let out = format(text, "\t", 4, 60);
        assert_eq!(words(text), words(&out), "words changed:\n{out}");
        assert_eq!(format(&out, "\t", 4, 60), out, "not idempotent");
        out
    }

    #[test]
    fn normalises_decoration() {
        assert_eq!(
            f("/** Adds two numbers.\n      *   @param a first\n  * @param bb second\n*/"),
            "/**\n\t * Adds two numbers.\n\t * @param a  first\n\t * @param bb second\n\t */"
        );
        assert_eq!(
            f("/*!\n   Plain body\n   without stars.\n*/"),
            "/*!\n\t * Plain body without stars.\n\t */"
        );
    }

    #[test]
    fn wraps_paragraphs() {
        let out = f(
            "/**\n * @brief A rather long brief sentence that will not fit on one line of the comment.\n * @return Something else that is also quite long and needs wrapping too, believe me.\n */",
        );
        assert_eq!(
            out,
            "/**\n\t * @brief A rather long brief sentence that will not fit\n\t *        on one line of the comment.\n\t * @return Something else that is also quite long and\n\t *         needs wrapping too, believe me.\n\t */"
        );
        // Short lines are joined.
        assert_eq!(
            f("/**\n * One\n * two\n * three.\n */"),
            "/**\n\t * One two three.\n\t */"
        );
    }

    #[test]
    fn keeps_code_and_structure() {
        let src = "/**\n * Brief.\n * Details here.\n *\n *\n * @code\n *   var x   = 1\n *     f(x)\n * @endcode\n * - item one\n *   continued\n * - item two\n * | a | b |\n * @file foo.ls\n */";
        assert_eq!(
            f(src),
            "/**\n\t * Brief. Details here.\n\t *\n\t * @code\n\t *   var x   = 1\n\t *     f(x)\n\t * @endcode\n\t * - item one continued\n\t * - item two\n\t * | a | b |\n\t * @file foo.ls\n\t */"
        );
        // A blank line between the brief and its details.
        assert_eq!(
            f("/**\n * @brief B.\n * @details D.\n */"),
            "/**\n\t * @brief B.\n\t *\n\t * @details D.\n\t */"
        );
        // A word that would start a list does not start a line.
        let out = f("/**\n * aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj kk - x\n */");
        assert!(!out.contains("* - x"), "{out}");
        // Inline code stays on one line.
        let out = f("/**\n * aaaa bbbb cccc dddd eeee ffff gggg hhhh iii `a b c` d\n */");
        assert!(out.contains("`a b c`"), "{out}");
    }

    #[test]
    fn recognises_blocks() {
        assert!(is_doc_block("/**\n */"));
        assert!(is_doc_block("/*!\n x */"));
        assert!(!is_doc_block("/** one line */"));
        assert!(!is_doc_block("/***\n banner */"));
        assert!(!is_doc_block("/*\n plain */"));
        assert!(!is_doc_block("/**<\n trailing */"));
    }
}
