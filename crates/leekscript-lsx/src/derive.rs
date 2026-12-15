//! Standard class methods generated from the fields: `copy`, `equals`, `hash`, `compare`,
//! `string`, and `@record` constructors.
//!
//! A method is generated for a class that has none of that name and arity (its parents
//! included) when
//! - code calls it on a value statically of that class (`x.copy()`, `this.equals(o)`), or
//! - the class asks for it: `@derive("copy", "equals", …)`, or `@record` (every method the
//!   fields allow, and a constructor taking the fields declared without initialiser, in order,
//!   when the class declares none).
//!
//! The subclasses of a class given a method get their own (they have more fields). The fields
//! are the instance fields of the class and its parents, in declaration order (parents first).
//!
//! | method | meaning | fields |
//! |---|---|---|
//! | `copy()` | `clone(this)`: shallow (the [`crate::copy`] pass makes it cheaper) | any |
//! | `equals(o)` | `o` is an instance of the class and every field `==` (arrays by value, objects by identity) | any |
//! | `hash()` | integer mix of the fields (`h * 31 + f`, booleans 0/1, `null` 0) | `integer`, `integer?`, `boolean` |
//! | `compare(o)` | −1, 0, 1 by the fields in order (`<` on the first that differs) | `integer`, `real`, `boolean` (and nullable) |
//! | `string()` | `C {a: 1, s: "x"}` (also what string conversion uses) | any |
//!
//! `hash` and `compare` on other field types are errors when asked for (define them by hand);
//! `@record` skips them.

use std::collections::{HashMap, HashSet};

use leekscript_analysis::{Analysis, ClassId, NodeId, Type, analyze_program};
use leekscript_syntax::ast::*;
use leekscript_syntax::{ParseOptions, Program, Span, Version, parse};

use crate::compile::Error;
use crate::visit::{VisitMut, walk_expr, walk_program};

/// The derivable methods: name and arity.
const METHODS: &[(&str, usize)] = &[
    ("copy", 0),
    ("equals", 1),
    ("hash", 0),
    ("compare", 1),
    ("string", 0),
];

/// Runs the pass (the program is lsx: v5 grammar).
pub fn run(program: &mut Program, source: &str) -> Vec<Error> {
    let wants_any = program.statements.iter().any(|s| {
        matches!(&s.kind, StmtKind::Class(c)
            if c.annotations.iter().any(|a| matches!(a.name.name.as_str(), "derive" | "record")))
    });
    let a = analyze_program(program, source, 5, false);
    // Requests: class → methods (and whether an error is due when impossible).
    let mut wanted: HashMap<ClassId, Vec<(&'static str, bool)>> = HashMap::new();
    let mut errors = Vec::new();
    let mut records: HashSet<ClassId> = HashSet::new();
    let mut calls = Calls {
        a: &a,
        found: Vec::new(),
    };
    walk_program(&mut calls, program);
    for (c, m) in calls.found {
        wanted.entry(c).or_default().push((m, true));
    }
    if wants_any {
        for s in &program.statements {
            let StmtKind::Class(c) = &s.kind else {
                continue;
            };
            let Some(&cid) = a.class_names.get(&c.name.name) else {
                continue;
            };
            for an in &c.annotations {
                match an.name.name.as_str() {
                    "record" => {
                        records.insert(cid);
                        for (m, _) in METHODS {
                            wanted.entry(cid).or_default().push((m, false));
                        }
                    }
                    "derive" => {
                        for arg in &an.args {
                            let ExprKind::String(s) = &arg.value.kind else {
                                errors.push(Error::new(
                                    "@derive takes method names as strings",
                                    arg.value.span,
                                ));
                                continue;
                            };
                            match METHODS.iter().find(|(m, _)| *m == s.value) {
                                Some((m, _)) => wanted.entry(cid).or_default().push((m, true)),
                                None => errors.push(Error::new(
                                    format!(
                                        "@derive: unknown method `{}` (copy, equals, hash, compare, string)",
                                        s.value
                                    ),
                                    arg.value.span,
                                )),
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    if wanted.is_empty() {
        return errors;
    }
    // Subclasses get their own.
    let mut children: HashMap<ClassId, Vec<ClassId>> = HashMap::new();
    for (id, c) in a.classes.iter().enumerate() {
        if let Some(p) = c.parent {
            children.entry(p).or_default().push(id as ClassId);
        }
    }
    let mut todo: Vec<(ClassId, &'static str, bool)> = Vec::new();
    for (c, ms) in &wanted {
        for &(m, strict) in ms {
            let mut stack = vec![*c];
            while let Some(k) = stack.pop() {
                todo.push((k, m, strict && k == *c));
                stack.extend(children.get(&k).into_iter().flatten().copied());
            }
        }
    }
    // Generated members by class name.
    let mut members: HashMap<String, Vec<String>> = HashMap::new();
    let mut seen: HashSet<(ClassId, &str)> = HashSet::new();
    for (c, m, strict) in todo {
        if !seen.insert((c, m)) {
            continue;
        }
        let arity = METHODS.iter().find(|(n, _)| *n == m).map_or(0, |x| x.1);
        if has_method(&a, c, m, arity) {
            continue;
        }
        let span = class_span(program, &a.classes[c].name);
        match method_source(&a, c, m) {
            Ok(src) => members
                .entry(a.classes[c].name.clone())
                .or_default()
                .push(src),
            Err(why) if strict => errors.push(Error::new(
                format!("cannot derive {}.{m}(): {why}", a.classes[c].name),
                span,
            )),
            Err(_) => {}
        }
    }
    for c in &records {
        let info = &a.classes[*c];
        if info.constructors.is_empty()
            && let Some(src) = record_constructor(program, &info.name)
        {
            members.entry(info.name.clone()).or_default().push(src);
        }
    }
    // Insert the parsed members.
    for s in &mut program.statements {
        let StmtKind::Class(c) = &mut s.kind else {
            continue;
        };
        let Some(srcs) = members.remove(&c.name.name) else {
            continue;
        };
        // Wrapped in a class of the same name: the parser knows it as a type.
        let text = format!("class {} {{\n{}\n}}", c.name.name, srcs.join("\n"));
        let p = parse(&text, &ParseOptions::new(Version::V5));
        let Some(StmtKind::Class(k)) = p.program.statements.into_iter().next().map(|s| s.kind)
        else {
            errors.push(Error::new(
                format!("internal: derived methods of {} do not parse", c.name.name),
                c.name.span,
            ));
            continue;
        };
        if !p.diagnostics.is_empty() {
            errors.push(Error::new(
                format!(
                    "internal: derived methods of {} do not parse: {text}",
                    c.name.name
                ),
                c.name.span,
            ));
            continue;
        }
        let span = c.name.span;
        let mut k = *k;
        let mut spanner = Respan(span);
        for m in &mut k.members {
            spanner.visit_member(m);
        }
        c.members.extend(k.members);
    }
    errors
}

/// Calls of derivable methods on a value statically of a class.
struct Calls<'a> {
    a: &'a Analysis,
    found: Vec<(ClassId, &'static str)>,
}

impl VisitMut for Calls<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Call { callee, args } = &e.kind
            && let ExprKind::Member { object, name, .. } = &callee.kind
            && let Some((m, _)) = METHODS
                .iter()
                .find(|(m, n)| *m == name.name && *n == args.len())
            && let Some(Type::Instance(c)) = self.a.types.get(&NodeId::of(&**object))
            && !has_method(self.a, *c, m, args.len())
        {
            self.found.push((*c, m));
        }
        walk_expr(self, e);
    }
}

fn has_method(a: &Analysis, c: ClassId, name: &str, n: usize) -> bool {
    a.class_chain(c).into_iter().any(|k| {
        a.classes[k]
            .methods
            .iter()
            .any(|m| m.name == name && m.min <= n && n <= m.max)
    })
}

fn class_span(program: &Program, name: &str) -> Span {
    program
        .statements
        .iter()
        .find_map(|s| match &s.kind {
            StmtKind::Class(c) if c.name.name == name => Some(c.name.span),
            _ => None,
        })
        .unwrap_or_default()
}

/// The instance fields of `c` and its parents (parents first): name and declared type.
fn fields(a: &Analysis, c: ClassId) -> Result<Vec<(String, Option<Type>)>, String> {
    let mut chain = a.class_chain(c);
    chain.reverse();
    let mut out = Vec::new();
    for k in chain {
        for f in &a.classes[k].fields {
            if k != c && f.access == Access::Private {
                return Err(format!(
                    "the private field {} of {} is not visible",
                    f.name, a.classes[k].name
                ));
            }
            out.push((f.name.clone(), f.declared.clone()));
        }
    }
    Ok(out)
}

/// A type without `| null`, and whether it had it.
fn base(t: &Type) -> (Type, bool) {
    if let Type::Union(list) = t
        && list.contains(&Type::Null)
    {
        let rest: Vec<&Type> = list.iter().filter(|x| **x != Type::Null).collect();
        if let [one] = rest.as_slice() {
            return ((*one).clone(), true);
        }
    }
    (t.clone(), false)
}

fn method_source(a: &Analysis, c: ClassId, m: &str) -> Result<String, String> {
    let class = &a.classes[c].name;
    let fs = fields(a, c)?;
    Ok(match m {
        "copy" => format!("{class} copy() {{ return clone(this) }}"),
        "equals" => {
            let mut parts = vec![format!("o instanceof {class}")];
            parts.extend(fs.iter().map(|(f, _)| format!("this.{f} == o.{f}")));
            format!("boolean equals(o) {{ return {} }}", parts.join(" && "))
        }
        "hash" => {
            let mut h = String::from("17");
            for (f, t) in &fs {
                let term = match t.as_ref().map(base) {
                    Some((Type::Int, false)) => format!("this.{f}"),
                    Some((Type::Int, true)) => format!("(this.{f} ?? 0)"),
                    Some((Type::Bool, _)) => format!("(this.{f} ? 1 : 0)"),
                    _ => return Err(format!("field {f} is not integer or boolean")),
                };
                h = format!("({h}) * 31 + {term}");
            }
            format!("integer hash() {{ return {h} }}")
        }
        "compare" => {
            let mut body = String::new();
            for (f, t) in &fs {
                if !matches!(
                    t.as_ref().map(base),
                    Some((Type::Int | Type::Real | Type::Bool, _))
                ) {
                    return Err(format!("field {f} is not integer, real or boolean"));
                }
                body.push_str(&format!(
                    "if (this.{f} != o.{f}) return this.{f} < o.{f} ? -1 : 1\n"
                ));
            }
            format!("integer compare(o) {{\n{body}return 0\n}}")
        }
        "string" => {
            let mut s = format!("\"{class} {{");
            for (i, (f, t)) in fs.iter().enumerate() {
                let sep = if i == 0 { "" } else { ", " };
                if matches!(t, Some(Type::Str)) {
                    s.push_str(&format!("{sep}{f}: \\\"\" + this.{f} + \"\\\""));
                } else {
                    s.push_str(&format!("{sep}{f}: \" + this.{f} + \""));
                }
            }
            s.push_str("}\"");
            format!("string string() {{ return {s} }}")
        }
        _ => unreachable!(),
    })
}

/// `@record`: a constructor taking the fields declared without initialiser.
fn record_constructor(program: &Program, class: &str) -> Option<String> {
    let c = program.statements.iter().find_map(|s| match &s.kind {
        StmtKind::Class(c) if c.name.name == class => Some(c),
        _ => None,
    })?;
    let mut params = Vec::new();
    let mut body = Vec::new();
    for m in &c.members {
        if let MemberKind::Field {
            ty,
            name,
            init: None,
        } = &m.kind
            && m.static_span.is_none()
        {
            let ty = ty
                .as_ref()
                .map(|t| format!("{} ", crate::print::type_text(t)))
                .unwrap_or_default();
            params.push(format!("{ty}{}", name.name));
            body.push(format!("this.{0} = {0}", name.name));
        }
    }
    if params.is_empty() {
        return None;
    }
    Some(format!(
        "constructor({}) {{\n{}\n}}",
        params.join(", "),
        body.join("\n")
    ))
}

/// Gives generated nodes the class name's range (errors point at the class).
pub(crate) struct Respan(pub(crate) Span);

impl VisitMut for Respan {
    fn visit_expr(&mut self, e: &mut Expr) {
        e.span = self.0;
        walk_expr(self, e);
    }
}
