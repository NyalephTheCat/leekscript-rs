//! Quick fixes found through the program: names close to an unknown one ("did you mean"), a
//! missing field or method created in its class (in whichever file declares it), and the
//! element types of a bare `Array` / `Map` / `Set` declaration.

use std::collections::HashMap;

use leekscript_analysis::Type;
use leekscript_syntax::Span;
use leekscript_syntax::ast::*;
use lsp_types as lsp;
use lsp_types::{CodeAction, CodeActionKind, CodeActionOrCommand, TextEdit};

use crate::program::Analysed;
use crate::uri::path_to_uri;

/// Diagnostic codes of an unknown name that a close known name may fix.
pub const UNKNOWN_NAME_CODES: [&str; 6] = [
    "UNKNOWN_VARIABLE_OR_FUNCTION",
    "CLASS_MEMBER_DOES_NOT_EXIST",
    "CLASS_STATIC_MEMBER_DOES_NOT_EXIST",
    "UNKNOWN_METHOD",
    "UNKNOWN_STATIC_METHOD",
    "UNKNOWN_FIELD",
];

/// The edit distance of two names (insertions, deletions, substitutions and swaps of
/// neighbours each cost 1; letters compared case aside, a name differing only by case is at
/// distance 0).
pub fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.to_lowercase().chars().collect();
    let b: Vec<char> = b.to_lowercase().chars().collect();
    let (n, m) = (a.len(), b.len());
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = v;
        }
    }
    d[n][m]
}

/// The known names closest to `name` (at most 3, closest first): within a third of its
/// length (at least 1).
pub fn closest<'a>(name: &str, known: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let limit = (name.chars().count() / 3).max(1);
    let mut found: Vec<(usize, &str)> = known
        .into_iter()
        .filter(|k| *k != name && !k.is_empty())
        .map(|k| (distance(name, k), k))
        .filter(|(d, _)| *d <= limit)
        .collect();
    found.sort();
    found.dedup_by(|a, b| a.1 == b.1);
    found
        .into_iter()
        .take(3)
        .map(|(_, k)| k.to_string())
        .collect()
}

/// A workspace edit of one file.
#[allow(clippy::mutable_key_type)] // `Uri` keys: hashed by their text.
fn workspace_edit(uri: lsp::Uri, edits: Vec<TextEdit>) -> lsp::WorkspaceEdit {
    let mut changes = HashMap::new();
    changes.insert(uri, edits);
    lsp::WorkspaceEdit {
        changes: Some(changes),
        ..Default::default()
    }
}

/// "Change to `x`" for each suggestion, replacing the diagnostic's range in `uri`.
pub fn did_you_mean(
    uri: &lsp::Uri,
    d: &lsp::Diagnostic,
    name: &str,
    suggestions: &[String],
) -> Vec<CodeActionOrCommand> {
    suggestions
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let edit = workspace_edit(
                uri.clone(),
                vec![TextEdit {
                    range: d.range,
                    new_text: s.clone(),
                }],
            );
            CodeActionOrCommand::CodeAction(CodeAction {
                title: format!("Change `{name}` to `{s}`"),
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: Some(vec![d.clone()]),
                edit: Some(edit),
                is_preferred: (i == 0 && suggestions.len() == 1).then_some(true),
                ..Default::default()
            })
        })
        .collect()
}

/// How a missing member is used where it is reported.
#[derive(Debug, Clone, PartialEq)]
pub enum Use {
    /// Called with these arguments (their source texts).
    Call(Vec<String>),
    /// Assigned a value of this type (when it can be written).
    Assigned(Option<String>),
    /// Read.
    Read,
}

/// How the member named at the combined span `name` is used in `p`: called, assigned or read.
pub fn member_use(p: &Analysed, name: Span) -> Use {
    let mut found = Use::Read;
    crate::walk::walk(&p.ast.statements, &mut |n, enter| {
        if !enter {
            return true;
        }
        let crate::walk::Node::Expr(e) = n else {
            return true;
        };
        if e.span.start > name.start || e.span.end < name.end {
            return false;
        }
        let is_member =
            |x: &Expr| matches!(&x.kind, ExprKind::Member { name: m, .. } if m.span == name);
        match &e.kind {
            ExprKind::Call { callee, args } if is_member(callee) => {
                found = Use::Call(args.iter().map(|a| p.text_of(a.span).to_string()).collect());
                false
            }
            ExprKind::Binary {
                op: BinaryOp::Assign,
                left,
                right,
                ..
            } if is_member(left) => {
                let t = p.analysis.type_of(&**right);
                found = Use::Assigned(writable(p, &t));
                false
            }
            _ => true,
        }
    });
    found
}

/// A type as LeekScript writes it, when it can be written and says more than `any` (no
/// `any` element type either).
pub fn writable(p: &Analysed, t: &Type) -> Option<String> {
    crate::actions::writable(p, t).filter(|s| !s.contains("any"))
}

/// The parameter names for a call's arguments: an argument that is a plain name gives it,
/// the others `argN`.
fn param_names(args: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (i, a) in args.iter().enumerate() {
        let plain = a
            .chars()
            .enumerate()
            .all(|(k, c)| c == '_' || c.is_alphabetic() || (k > 0 && c.is_ascii_digit()));
        let mut n = if plain && !a.is_empty() && a != "this" && a != "null" {
            a.clone()
        } else {
            format!("arg{}", i + 1)
        };
        while out.contains(&n) {
            n.push('_');
        }
        out.push(n);
    }
    out
}

/// "Create field / method `m` in class `C`": a member added at the end of the class, in the
/// file declaring it. `statics`: a static member (`C.m`).
pub fn create_member(
    p: &Analysed,
    d: &lsp::Diagnostic,
    class: &str,
    member: &str,
    statics: bool,
    usage: &Use,
) -> Option<CodeActionOrCommand> {
    let (decl, span) = p.ast.statements.iter().find_map(|s| match &s.kind {
        StmtKind::Class(c) if c.name.name == class => Some((c, s.span)),
        _ => None,
    })?;
    let (file, _) = p.locate(span.start as usize);
    let f = &p.files[file];
    let end = (span.end as usize).checked_sub(f.start)?;
    let close = f.text[..end].rfind('}')?;
    // The members' indentation, else one tab more than the class line.
    let line_start = |at: usize| f.text[..at].rfind('\n').map_or(0, |i| i + 1);
    let class_line = line_start((span.start as usize).saturating_sub(f.start));
    let class_indent: String = f.text[class_line..]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let indent = decl
        .members
        .last()
        .map(|m| {
            let at = line_start((m.span.start as usize).saturating_sub(f.start));
            f.text[at..]
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .collect::<String>()
        })
        .unwrap_or_else(|| format!("{class_indent}\t"));
    let unit = indent.strip_prefix(class_indent.as_str()).unwrap_or("\t");
    let st = if statics { "static " } else { "" };
    let (what, text) = match usage {
        Use::Call(args) => (
            "method",
            format!(
                "{indent}{st}{member}({}) {{\n{indent}{unit}// TODO\n{indent}}}\n",
                param_names(args).join(", ")
            ),
        ),
        Use::Assigned(Some(t)) => ("field", format!("{indent}{st}{t} {member}\n")),
        Use::Assigned(None) | Use::Read => ("field", format!("{indent}{st}{member}\n")),
    };
    // On its own line before the closing brace.
    let own_line = f.text[..close]
        .trim_end_matches([' ', '\t'])
        .ends_with('\n');
    let (at, new_text) = if own_line {
        (line_start(close), text)
    } else {
        (close, format!("\n{text}{class_indent}"))
    };
    let range = f.lines.range(&f.text, at, at);
    let edit = workspace_edit(path_to_uri(&f.path), vec![TextEdit { range, new_text }]);
    let kind = if statics { "static " } else { "" };
    Some(CodeActionOrCommand::CodeAction(CodeAction {
        title: format!("Create {kind}{what} `{member}` in class `{class}`"),
        kind: Some(CodeActionKind::QUICKFIX),
        diagnostics: Some(vec![d.clone()]),
        edit: Some(edit),
        ..Default::default()
    }))
}

/// For a declaration typed with a bare `Array`, `Set` or `Map` whose initialiser's type is
/// known (`Array cells = [1, 2]`): "Declare the element type" (`Array<integer> cells`).
pub fn type_arguments(p: &Analysed, ty: &TypeExpr, init: &Expr) -> Option<(Span, String)> {
    let bare = matches!(
        ty.kind,
        TypeKind::Array(None) | TypeKind::Set(None) | TypeKind::Map(None)
    );
    if !bare {
        return None;
    }
    let t = p.analysis.type_of(init);
    let fits = matches!(
        (&ty.kind, &t),
        (TypeKind::Array(None), Type::Array(_))
            | (TypeKind::Set(None), Type::Set(_))
            | (TypeKind::Map(None), Type::Map(..))
    );
    if !fits {
        return None;
    }
    let s = writable(p, &t)?;
    s.contains('<').then_some((ty.span, s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distances_and_suggestions() {
        assert_eq!(distance("getLife", "getlife"), 0);
        assert_eq!(distance("cost", "cots"), 1);
        assert_eq!(distance("price", "prize"), 1);
        assert_eq!(distance("abc", "xyz"), 3);
        let known = ["getLife", "getLevel", "getCell", "debug"];
        assert_eq!(closest("getLif", known), vec!["getLife"]);
        assert_eq!(closest("getCel", known), vec!["getCell"]);
        assert!(closest("zzz", known).is_empty());
        assert_eq!(
            param_names(&["cell".into(), "1".into(), "cell".into()]),
            vec!["cell", "arg2", "cell_"]
        );
    }
}
