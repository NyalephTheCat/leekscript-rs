//! What lsx makes of a declaration, in words, for an editor's hover: a value class's
//! representation, a packed field's bits, an `@inline` function's expansion, and the other
//! annotations with a build-time meaning.

use std::collections::HashMap;

use leekscript_syntax::Span;
use leekscript_syntax::ast::*;

/// A declaration's note: the span of its name, and the text.
pub type Note = (Span, String);

/// The notes of the program's top-level declarations and class members.
pub fn collect(program: &Program) -> Vec<Note> {
    let mut out = Vec::new();
    for s in &program.statements {
        let s = match &s.kind {
            StmtKind::Export(ExportDecl::Decl(d)) => &**d,
            _ => s,
        };
        match &s.kind {
            StmtKind::Function(f) => {
                if let Some(n) = function_note(&f.annotations) {
                    out.push((f.name.span, n));
                }
            }
            StmtKind::Class(c) => class(c, &mut out),
            _ => {}
        }
    }
    out
}

fn has<'a>(annotations: &'a [Annotation], name: &str) -> Option<&'a Annotation> {
    annotations.iter().find(|a| a.name.name == name)
}

fn args(a: &Annotation) -> Vec<String> {
    a.args
        .iter()
        .map(|x| match &x.value.kind {
            ExprKind::String(s) => s.value.clone(),
            ExprKind::Number(n) => n.raw.clone(),
            _ => String::new(),
        })
        .collect()
}

fn function_note(annotations: &[Annotation]) -> Option<String> {
    let mut notes = Vec::new();
    if has(annotations, "inline").is_some() {
        notes.push("`@inline`: its body is expanded where it is called (no call costs)".into());
    }
    if has(annotations, "comptime").is_some() {
        notes.push("`@comptime`: evaluated at build time".into());
    }
    if let Some(a) = has(annotations, "memo") {
        let per = if args(a).first().is_some_and(|w| w == "fight") {
            "fight"
        } else {
            "turn"
        };
        notes.push(format!("`@memo`: results cached per {per}"));
    }
    if has(annotations, "debug").is_some() {
        notes.push("`@debug`: kept in debug builds only".into());
    }
    if let Some(a) = has(annotations, "cfg") {
        let f = args(a).join(", ");
        notes.push(format!("`@cfg`: kept when the build enables `{f}`"));
    }
    if has(annotations, "extension").is_some() {
        notes.push("`@extension`: also called as a method of its first argument".into());
    }
    if let Some(a) = has(annotations, "operator") {
        let op = args(a).join("");
        notes.push(format!("`@operator`: `a {op} b` calls it"));
    }
    if has(annotations, "profile").is_some() {
        notes.push("`@profile`: per-statement operations in profiling builds".into());
    }
    (!notes.is_empty()).then(|| notes.join("\n\n"))
}

fn class(c: &ClassDecl, out: &mut Vec<Note>) {
    let fields: Vec<(&Option<TypeExpr>, &Ident)> = c
        .members
        .iter()
        .filter(|m| m.static_span.is_none() && has(&m.annotations, "packed").is_none())
        .filter_map(|m| match &m.kind {
            MemberKind::Field { ty, name, .. } => Some((ty, name)),
            _ => None,
        })
        .collect();
    let ty = |t: &Option<TypeExpr>| t.as_ref().map_or("any".into(), type_text);
    let mut notes = Vec::new();
    if has(&c.annotations, "value").is_some() {
        let packed = c
            .members
            .iter()
            .any(|m| has(&m.annotations, "packed").is_some());
        notes.push(match fields.as_slice() {
            _ if packed => {
                "`@value`: no object at run time: a value is one integer, its packed fields".into()
            }
            [(t, f)] => format!(
                "`@value`: no object at run time: a value is its field `{} {}`; methods become functions",
                ty(t),
                f.name
            ),
            _ => format!(
                "`@value` struct: no object at run time: a value is one variable per field ({})",
                fields
                    .iter()
                    .map(|(t, f)| format!("`{} {}`", ty(t), f.name))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        });
    }
    if has(&c.annotations, "record").is_some() {
        notes.push(
            "`@record`: constructor from the fields, `copy`, `equals`, `hash`, `compare` and `string` generated"
                .into(),
        );
    }
    if let Some(a) = has(&c.annotations, "derive") {
        notes.push(format!("`@derive`: {} generated", args(a).join(", ")));
    }
    if c.interface {
        notes.push(
            "interface (lsx): erased; its default methods are copied into the classes".into(),
        );
    }
    if !notes.is_empty() {
        out.push((c.name.span, notes.join("\n\n")));
    }
    // Members.
    let mut storages: HashMap<String, u32> = HashMap::new();
    for m in &c.members {
        match &m.kind {
            MemberKind::Field { name, .. } => {
                if let Some(a) = has(&m.annotations, "packed")
                    && let [storage, bits] = args(a).as_slice()
                    && let Ok(bits) = bits.parse::<u32>()
                {
                    let at = storages.entry(storage.clone()).or_insert(0);
                    let hi = *at + bits - 1;
                    out.push((
                        name.span,
                        format!(
                            "`@packed`: bits {}–{hi} of `{storage}` ({bits} bits, values 0 to {})",
                            *at,
                            (1u128 << bits) - 1
                        ),
                    ));
                    *at += bits;
                } else if let Some(a) = has(&m.annotations, "range") {
                    let r = match args(a).as_slice() {
                        [n] => format!("0 … {n} − 1"),
                        [lo, hi] => format!("{lo} … {hi} − 1"),
                        _ => String::new(),
                    };
                    out.push((
                        name.span,
                        format!(
                            "`@range`: always in {r}: its getters without parameters become build-time tables"
                        ),
                    ));
                }
            }
            MemberKind::Method { name, .. } => {
                if let Some(n) = function_note(&m.annotations) {
                    out.push((name.span, n));
                }
            }
            MemberKind::Constructor { .. } => {}
        }
    }
}

fn type_text(t: &TypeExpr) -> String {
    match &t.kind {
        TypeKind::Named(n) => n.clone(),
        TypeKind::Nullable(x) => format!("{}?", type_text(x)),
        _ => "…".into(),
    }
}
