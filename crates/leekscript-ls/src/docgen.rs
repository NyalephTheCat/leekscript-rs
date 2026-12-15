//! Documentation skeletons: typing `/**` on the line above a function, method, constructor,
//! class, field or variable offers a completion that fills the comment with `@brief`, one
//! `@param` per parameter (with its type when it is known) and `@return` when the function
//! returns a value.

use leekscript_analysis::Type;
use leekscript_syntax::ast::{MemberKind, Param, ReturnSpec, Stmt, StmtKind};
use leekscript_syntax::{ParseOptions, parse_with_classes};
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionTextEdit, InsertTextFormat, Position, Range,
    TextEdit,
};

use crate::walk::{Node, walk};
use crate::workspace::Entry;

/// What is documented.
struct Target {
    /// Parameters: name and type (written or inferred).
    params: Vec<(String, Option<String>)>,
    /// Whether to write `@return`, with the type when known.
    ret: Option<Option<String>>,
}

/// The skeleton completion when the cursor follows a lone `/**` (optionally closed by `*/`
/// on the same line) above a declaration.
pub fn skeleton(
    e: Option<&Entry>,
    file: Option<usize>,
    text: &str,
    pos: Position,
    cursor: usize,
) -> Option<CompletionItem> {
    let line_start = text[..cursor].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[cursor..].find('\n').map_or(text.len(), |i| cursor + i);
    let before = &text[line_start..cursor];
    let after = text[cursor..line_end].trim();
    let indent: String = before.chars().take_while(|c| c.is_whitespace()).collect();
    if before.trim() != "/**" || !(after.is_empty() || after == "*/") {
        return None;
    }
    let stub_start = line_start + indent.len();
    // The text without the stub (same offsets), parsed on its own.
    let mut blanked = String::with_capacity(text.len());
    blanked.push_str(&text[..stub_start]);
    blanked.extend(std::iter::repeat_n(' ', line_end - stub_start));
    blanked.push_str(&text[line_end..]);
    let (version, classes): (_, Vec<&str>) = match e {
        Some(e) => (
            e.prog.version,
            e.prog
                .analysis
                .class_names
                .keys()
                .map(String::as_str)
                .collect(),
        ),
        None => (leekscript_syntax::Version::V4, Vec::new()),
    };
    let parsed = parse_with_classes(
        &blanked,
        &ParseOptions {
            version,
            strict: false,
            allow_unreleased: true,
            lsx: false,
        },
        &classes,
    );
    let target = find(&parsed.program.statements, &blanked, line_end, e, file)?;
    let mut lines = vec!["/**".to_string(), " * @brief ${1}".to_string()];
    let mut k = 2;
    for (name, ty) in &target.params {
        let ty = ty.as_ref().map_or(String::new(), |t| format!("({t}) "));
        lines.push(format!(" * @param {name} {ty}${{{k}}}"));
        k += 1;
    }
    if let Some(ty) = &target.ret {
        let ty = ty.as_ref().map_or(String::new(), |t| format!("({t}) "));
        lines.push(format!(" * @return {ty}${{{k}}}"));
    }
    lines.push(" */".to_string());
    let snippet = lines.join(&format!("\n{indent}"));
    let start = Position::new(pos.line, (stub_start - line_start) as u32);
    let end = Position::new(
        pos.line,
        pos.character + text[cursor..line_end].encode_utf16().count() as u32,
    );
    Some(CompletionItem {
        label: "/** */".into(),
        kind: Some(CompletionItemKind::SNIPPET),
        detail: Some("Documentation comment".into()),
        filter_text: Some("/**".into()),
        sort_text: Some("\0".into()),
        preselect: Some(true),
        insert_text_format: Some(InsertTextFormat::SNIPPET),
        text_edit: Some(CompletionTextEdit::Edit(TextEdit {
            range: Range::new(start, end),
            new_text: snippet,
        })),
        ..Default::default()
    })
}

/// The declaration starting right after `from` (only blanks between).
fn find(
    stmts: &[Stmt],
    text: &str,
    from: usize,
    e: Option<&Entry>,
    file: Option<usize>,
) -> Option<Target> {
    let next = from + (text[from..].len() - text[from..].trim_start().len());
    let mut found = None;
    walk(stmts, &mut |n, enter| {
        if !enter || found.is_some() {
            return false;
        }
        let span = n.span();
        if (span.end as usize) < next {
            return false;
        }
        if span.start as usize == next {
            found = target(n, text, e, file);
            if found.is_some() {
                return false;
            }
        }
        true
    });
    found
}

fn type_text(text: &str, t: &leekscript_syntax::ast::TypeExpr) -> String {
    text[t.span.start as usize..t.span.end as usize].to_string()
}

/// The analysed type of a parameter at the same place in the analysed text.
fn inferred_param(e: Option<&Entry>, file: Option<usize>, p: &Param) -> Option<String> {
    let (e, fi) = (e?, file?);
    let prog = &e.prog;
    let at = prog.global_offset(fi, p.name.span.start as usize);
    let o = prog.index.occ_at(at)?;
    let crate::index::Sym::Local(v) = o.sym else {
        return None;
    };
    if prog.analysis.vars[v].name != p.name.name {
        return None;
    }
    let t = prog
        .index
        .var_types
        .get(&v)
        .cloned()
        .unwrap_or_else(|| prog.analysis.vars[v].ty.clone());
    shown(&t, prog)
}

fn shown(t: &Type, prog: &crate::program::Analysed) -> Option<String> {
    if t.is_any() || matches!(t, Type::Null | Type::Void) {
        return None;
    }
    Some(t.display(&prog.analysis))
}

fn params(
    text: &str,
    ps: &[Param],
    e: Option<&Entry>,
    file: Option<usize>,
) -> Vec<(String, Option<String>)> {
    ps.iter()
        .map(|p| {
            let ty =
                p.ty.as_ref()
                    .map(|t| type_text(text, t))
                    .or_else(|| inferred_param(e, file, p));
            (p.name.name.clone(), ty)
        })
        .collect()
}

/// Whether a body returns a value (nested functions aside).
fn returns_value(body: &[Stmt]) -> bool {
    let mut found = false;
    walk(body, &mut |n, enter| {
        if !enter || found {
            return false;
        }
        match n {
            Node::Stmt(s) => match &s.kind {
                StmtKind::Return(r) => {
                    found |= r.value.is_some();
                    true
                }
                StmtKind::Function(_) | StmtKind::Class(_) => false,
                _ => true,
            },
            Node::Expr(x) => !matches!(
                x.kind,
                leekscript_syntax::ast::ExprKind::Function(_)
                    | leekscript_syntax::ast::ExprKind::Lambda(_)
            ),
            _ => true,
        }
    });
    found
}

/// The inferred return type of the analysed function whose name is at `name` in the file.
fn inferred_return(e: Option<&Entry>, file: Option<usize>, name: usize) -> Option<String> {
    let (e, fi) = (e?, file?);
    let prog = &e.prog;
    let key = prog.global_offset(fi, name) as u32;
    let t = prog.index.targets.iter().find(|t| t.key == key)?;
    let f = t.func?;
    let mut body = None;
    walk(&prog.ast.statements, &mut |n, enter| {
        if !enter || body.is_some() {
            return false;
        }
        match n {
            Node::Stmt(Stmt {
                kind: StmtKind::Function(fd),
                ..
            }) if fd.name.span.start == key => body = Some(&fd.body),
            Node::Member(m) => {
                if let MemberKind::Method { name, body: b, .. } = &m.kind
                    && name.span.start == key
                {
                    body = Some(b);
                }
            }
            _ => {}
        }
        true
    });
    let t = crate::inlay::return_type(prog, f, body?)?;
    shown(&t, prog)
}

fn ret(
    text: &str,
    declared: Option<&leekscript_syntax::ast::TypeExpr>,
    body: &[Stmt],
    e: Option<&Entry>,
    file: Option<usize>,
    name: usize,
) -> Option<Option<String>> {
    match declared {
        Some(t) => {
            let s = type_text(text, t);
            (s != "void").then_some(Some(s))
        }
        None => returns_value(body).then(|| inferred_return(e, file, name)),
    }
}

fn target(n: Node<'_>, text: &str, e: Option<&Entry>, file: Option<usize>) -> Option<Target> {
    match n {
        Node::Stmt(s) => match &s.kind {
            StmtKind::Function(f) => {
                let declared = match &f.ret {
                    Some(ReturnSpec::Type(t)) => Some(t),
                    Some(ReturnSpec::Guard { .. }) => None,
                    None => None,
                };
                let r = match &f.ret {
                    Some(ReturnSpec::Guard { .. }) => Some(Some("boolean".to_string())),
                    _ => ret(
                        text,
                        declared,
                        &f.body.statements,
                        e,
                        file,
                        f.name.span.start as usize,
                    ),
                };
                Some(Target {
                    params: params(text, &f.params, e, file),
                    ret: r,
                })
            }
            StmtKind::Class(_) | StmtKind::Var(_) | StmtKind::Global(_) => Some(Target {
                params: Vec::new(),
                ret: None,
            }),
            StmtKind::Export(_) => None,
            _ => None,
        },
        Node::Member(m) => match &m.kind {
            MemberKind::Method {
                ret: r,
                name,
                params: ps,
                guard,
                body,
                ..
            } => Some(Target {
                params: params(text, ps, e, file),
                ret: if guard.is_some() {
                    Some(Some("boolean".into()))
                } else {
                    ret(
                        text,
                        r.as_ref(),
                        &body.statements,
                        e,
                        file,
                        name.span.start as usize,
                    )
                },
            }),
            MemberKind::Constructor { params: ps, .. } => Some(Target {
                params: params(text, ps, e, file),
                ret: None,
            }),
            MemberKind::Field { .. } => Some(Target {
                params: Vec::new(),
                ret: None,
            }),
        },
        _ => None,
    }
}
