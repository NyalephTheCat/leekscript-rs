//! Tabulated getters: the field of a value class declares its range, and the getters computed
//! from it become build-time tables.
//!
//! ```text
//! @value class Cell {                       @value class Cell {
//!     @range(613) integer id                    integer id
//!     get row() { return id \ 35 * 2 … }  →     get row() { return Cell_row[id] }
//! }                                         }
//!                                           global Cell_row = [the 613 rows]   (→ Lsx.Cell_row)
//! ```
//!
//! - `@range(n)` (values `0 … n - 1`) or `@range(lo, hi)` (`lo … hi - 1`) on the one field of a
//!   `@value` class promises the field is always in that range (outside it a getter reads
//!   `null`).
//! - Tabulated: the instance getters and methods without parameters that do not change the
//!   value and cost more to compute than a table read (one operation): `id \ 35` (5) is
//!   tabulated, `id << 1` (1) is not.
//! - The table is the global `C_p` (`C_p2` … when the name is taken), placed after the class
//!   and after the globals the class reads; the tables of one class in the order their
//!   formulas use them. It stays when [`crate::autocomptime`] computes it at build time and
//!   its elements are scalars (numbers, booleans, strings, `null`: sharing them shares
//!   nothing); otherwise ([`settle`]) the getter computes its formula again.
//! - Only when optimising (not in strict mode): otherwise the annotation is dropped.

use std::collections::{HashMap, HashSet};

use leekscript_syntax::ast::*;
use leekscript_syntax::{ParseOptions, Span, Version, parse};

use crate::compile::Error;
use crate::query::{Names, root, written};
use crate::visit::*;

/// A generated table, settled once build-time evaluation ran.
pub struct Table {
    /// The global holding it.
    global: String,
    /// The function computing one element (the formula method, lowered).
    formula: String,
}

/// Tabulates the getters of the `@range` fields of `program`; the tables made.
pub fn run(program: &mut Program, optimize: bool) -> (Vec<Error>, Vec<Table>) {
    let mut errors = Vec::new();
    let mut ranged = Vec::new();
    for (k, s) in program.statements.iter_mut().enumerate() {
        let StmtKind::Class(c) = &mut s.kind else {
            continue;
        };
        let is_value = c.annotations.iter().any(|a| a.name.name == "value");
        for m in &mut c.members {
            let Some(at) = m.annotations.iter().position(|a| a.name.name == "range") else {
                continue;
            };
            let a = m.annotations.remove(at);
            let MemberKind::Field { name, .. } = &m.kind else {
                errors.push(Error::new("@range: on a field", a.span));
                continue;
            };
            if !is_value || m.static_span.is_some() {
                errors.push(Error::new("@range: on the field of a @value class", a.span));
                continue;
            }
            match bounds(&a) {
                Some((lo, hi)) if lo < hi => ranged.push((k, name.name.clone(), lo, hi)),
                _ => errors.push(Error::new(
                    "@range(n) or @range(lo, hi): integer literals, lo < hi",
                    a.span,
                )),
            }
        }
    }
    if !optimize || !errors.is_empty() || ranged.is_empty() {
        return (errors, Vec::new());
    }
    let mut taken = Names::default();
    walk_program(&mut taken, program);
    let mut tables = Vec::new();
    // Insertions (position, order made, statement).
    let mut inserts: Vec<(usize, usize, Stmt)> = Vec::new();
    for (k, field, lo, hi) in ranged {
        let StmtKind::Class(c) = &mut program.statements[k].kind else {
            unreachable!("a class")
        };
        let class = c.name.name.clone();
        let span = c.name.span;
        let mut made: Vec<(String, String, Names)> = Vec::new();
        let mut hidden = Vec::new();
        for m in &mut c.members {
            let instance = m.static_span.is_none();
            let MemberKind::Method {
                name, params, body, ..
            } = &m.kind
            else {
                continue;
            };
            if !instance
                || !params.is_empty()
                || name.name.starts_with("set_")
                || changes(body, &field)
                || cost(body) < 2
            {
                continue;
            }
            let property = name.name.strip_prefix("get_").unwrap_or(&name.name);
            let mut global = format!("{class}_{property}");
            let mut n = 2;
            while taken.count(&global) > 0 {
                global = format!("{class}_{property}{n}");
                n += 1;
            }
            taken.add(&global);
            let formula = format!("__lsxTab_{}", name.name);
            tables.push(Table {
                global: global.clone(),
                // ([`crate::values`]' name for the method)
                formula: format!("{class}_{formula}"),
            });
            let mut moved = m.clone();
            if let MemberKind::Method { name, .. } = &mut moved.kind {
                name.name = formula.clone();
            }
            made.push((global.clone(), formula, Names::of_member(&moved)));
            hidden.push(moved);
            if let MemberKind::Method { body, .. } = &mut m.kind {
                *body = generated_block(&format!("return {global}[{field}];"), body.span);
            }
        }
        if made.is_empty() {
            continue;
        }
        let StmtKind::Class(c) = &mut program.statements[k].kind else {
            unreachable!("a class")
        };
        c.members.extend(hidden);
        let members = c.members.clone();
        for (global, formula) in order(&made) {
            let at = after_reads(program, &members, &formula);
            let text = format!(
                "global {global} = (function () {{ var t = []; for (var i in [{lo} .. {}]) {{ push(t, new {class}(i).{formula}()); }} return t; }})();",
                hi - 1
            );
            inserts.push((at, inserts.len(), generated_stmt(&text, span)));
        }
    }
    // From the last, a position's statements from the last made.
    inserts.sort_by_key(|(at, n, _)| std::cmp::Reverse((*at, *n)));
    for (at, _, stmt) in inserts {
        program.statements.insert(at, stmt);
    }
    (errors, tables)
}

/// Keeps the tables [`crate::autocomptime`] made build-time fields of scalars; the others go,
/// their reads `T[e]` becoming calls of the formula. How many stay.
pub fn settle(program: &mut Program, tables: &[Table]) -> usize {
    let fields: HashMap<String, bool> = program
        .statements
        .iter()
        .filter_map(|s| match &s.kind {
            StmtKind::Class(c) if c.name.name == crate::comptime::CLASS => Some(&c.members),
            _ => None,
        })
        .flatten()
        .filter_map(|m| match &m.kind {
            MemberKind::Field {
                name,
                init: Some(v),
                ..
            } => Some((name.name.clone(), scalars(v))),
            _ => None,
        })
        .collect();
    let (kept, dropped): (Vec<&Table>, Vec<&Table>) = tables
        .iter()
        .partition(|t| fields.get(&t.global).copied() == Some(true));
    if dropped.is_empty() {
        return kept.len();
    }
    let formulas: HashMap<&str, &str> = dropped
        .iter()
        .map(|t| (t.global.as_str(), t.formula.as_str()))
        .collect();
    walk_program(&mut Recompute(&formulas), program);
    for s in &mut program.statements {
        match &mut s.kind {
            StmtKind::Global(g) => g
                .items
                .retain(|i| !formulas.contains_key(i.name.name.as_str())),
            StmtKind::Class(c) if c.name.name == crate::comptime::CLASS => {
                c.members.retain(|m| {
                    !matches!(&m.kind, MemberKind::Field { name, .. }
                        if formulas.contains_key(name.name.as_str()))
                });
            }
            _ => {}
        }
    }
    program.statements.retain(|s| match &s.kind {
        StmtKind::Global(g) => !g.items.is_empty(),
        StmtKind::Class(c) if c.name.name == crate::comptime::CLASS => !c.members.is_empty(),
        _ => true,
    });
    kept.len()
}

/// Whether a literal is an array of scalars.
fn scalars(v: &Expr) -> bool {
    let ExprKind::Array(items) = &v.kind else {
        return false;
    };
    items.iter().all(|e| match &e.kind {
        ExprKind::Number(_) | ExprKind::String(_) | ExprKind::Bool(_) | ExprKind::Null => true,
        ExprKind::Unary {
            op: UnaryOp::Neg,
            operand,
            ..
        } => matches!(operand.kind, ExprKind::Number(_)),
        _ => false,
    })
}

/// Reads `T[e]` / `Lsx.T[e]` of dropped tables → `formula(e)`.
struct Recompute<'a>(&'a HashMap<&'a str, &'a str>);

impl VisitMut for Recompute<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        let ExprKind::Index { target, index, .. } = &e.kind else {
            return;
        };
        let table = match &target.kind {
            ExprKind::Ident(n) => n,
            ExprKind::Member { object, name, .. } if matches!(&object.kind, ExprKind::Ident(c) if c == crate::comptime::CLASS) => {
                &name.name
            }
            _ => return,
        };
        if let Some(f) = self.0.get(table.as_str()) {
            e.kind = ExprKind::Call {
                callee: Box::new(Expr {
                    kind: ExprKind::Ident((*f).to_string()),
                    span: e.span,
                }),
                args: vec![(**index).clone()],
            };
        }
    }
}

/// The range of a `@range` annotation.
fn bounds(a: &Annotation) -> Option<(i64, i64)> {
    let int = |e: &Expr| match &e.kind {
        ExprKind::Number(NumberLit {
            value: NumberValue::Integer(n),
            ..
        }) => Some(*n),
        _ => None,
    };
    match a.args.as_slice() {
        [n] if n.name.is_none() => Some((0, int(&n.value)?)),
        [lo, hi] if lo.name.is_none() && hi.name.is_none() => {
            Some((int(&lo.value)?, int(&hi.value)?))
        }
        _ => None,
    }
}

/// Whether a method body assigns the value's field.
fn changes(body: &Block, field: &str) -> bool {
    let mut found = false;
    let mut b = body.clone();
    struct W<'a>(&'a str, &'a mut bool);
    impl VisitMut for W<'_> {
        fn visit_expr(&mut self, e: &mut Expr) {
            if let Some(t) = written(e) {
                let this = matches!(&t.kind, ExprKind::Member { object, name, .. }
                    if matches!(object.kind, ExprKind::This) && name.name == self.0);
                if this || root(t).is_some_and(|(n, _)| n == self.0) {
                    *self.1 = true;
                }
            }
            walk_expr(self, e);
        }
    }
    walk_block(&mut W(field, &mut found), &mut b);
    found
}

/// Operations a getter body costs, roughly (operations spec §2.2): one `return e` costs its
/// operators and reads (a `this` field is the value itself: free); anything else, or a call,
/// counts as expensive.
fn cost(body: &Block) -> usize {
    const MANY: usize = 10;
    fn ops(e: &Expr) -> usize {
        match &e.kind {
            ExprKind::Number(_)
            | ExprKind::Bool(_)
            | ExprKind::Null
            | ExprKind::String(_)
            | ExprKind::Ident(_)
            | ExprKind::This => 0,
            ExprKind::Paren(x) => ops(x),
            ExprKind::Member { object, .. } => ops(object),
            ExprKind::Index { target, index, .. } => 1 + ops(target) + ops(index),
            ExprKind::Unary { operand, .. } => 1 + ops(operand),
            ExprKind::Binary {
                op, left, right, ..
            } => {
                let op = match op {
                    BinaryOp::Div | BinaryOp::IntDiv | BinaryOp::Mod => 5,
                    BinaryOp::Mul if power_of_two(left) || power_of_two(right) => 1,
                    BinaryOp::Mul => 2,
                    BinaryOp::Pow => MANY,
                    _ => 1,
                };
                op + ops(left) + ops(right)
            }
            ExprKind::Ternary {
                cond,
                then,
                otherwise,
            } => 1 + ops(cond) + ops(then).max(ops(otherwise)),
            _ => MANY,
        }
    }
    fn power_of_two(e: &Expr) -> bool {
        matches!(&e.kind, ExprKind::Number(NumberLit { value: NumberValue::Integer(n), .. })
            if *n > 0 && (*n as u64).is_power_of_two())
    }
    match body.statements.as_slice() {
        [
            Stmt {
                kind:
                    StmtKind::Return(ReturnStmt {
                        value: Some(e),
                        optional: false,
                        ..
                    }),
                ..
            },
        ] => ops(e),
        _ => MANY,
    }
}

/// The tables of one class in an order where a formula's tables come before it (member order
/// otherwise).
fn order(made: &[(String, String, Names)]) -> Vec<(String, String)> {
    let mut left: Vec<usize> = (0..made.len()).collect();
    let mut out = Vec::new();
    while !left.is_empty() {
        let ready = left
            .iter()
            .position(|&i| {
                left.iter().all(|&j| {
                    j == i || {
                        // `get_p` / `p` of table j used by formula i.
                        let getter = made[j].1.trim_start_matches("__lsxTab_");
                        made[i].2.count(getter) == 0
                            && made[i].2.count(getter.trim_start_matches("get_")) == 0
                    }
                })
            })
            .unwrap_or(0);
        let i = left.remove(ready);
        out.push((made[i].0.clone(), made[i].1.clone()));
    }
    out
}

/// The position after the top-level globals method `formula` reads, through the methods of
/// its class and the functions it calls (the first when none: classes and functions are
/// declared before any code runs).
fn after_reads(program: &Program, members: &[ClassMember], formula: &str) -> usize {
    let mut code: HashMap<&str, Names> = members
        .iter()
        .filter_map(|m| match &m.kind {
            MemberKind::Method { name, .. } => Some((name.name.as_str(), Names::of_member(m))),
            _ => None,
        })
        .collect();
    for s in &program.statements {
        if let StmtKind::Function(f) = &s.kind {
            code.insert(&f.name.name, Names::of_stmt(s));
        }
    }
    let mut reads = HashSet::new();
    let mut todo = vec![formula.to_string()];
    while let Some(n) = todo.pop() {
        for callee in [n.clone(), format!("get_{n}")] {
            if let Some(names) = code.remove(callee.as_str()) {
                todo.extend(names.0.keys().cloned());
            }
        }
        reads.insert(n);
    }
    program
        .statements
        .iter()
        .rposition(|s| {
            matches!(&s.kind, StmtKind::Global(g)
                if g.items.iter().any(|i| reads.contains(&i.name.name)))
        })
        .map_or(0, |i| i + 1)
}

fn parsed(text: &str) -> Vec<Stmt> {
    let options = ParseOptions {
        lsx: true,
        ..ParseOptions::new(Version::V5)
    };
    let p = parse(text, &options);
    debug_assert!(p.diagnostics.is_empty(), "{text}: {:?}", p.diagnostics);
    p.program.statements
}

fn generated_stmt(text: &str, span: Span) -> Stmt {
    let mut s = parsed(text).remove(0);
    crate::derive::Respan(span).visit_stmt(&mut s);
    s.span = span;
    s
}

fn generated_block(text: &str, span: Span) -> Block {
    let mut statements = parsed(text);
    for s in &mut statements {
        crate::derive::Respan(span).visit_stmt(s);
        s.span = span;
    }
    Block { statements, span }
}
