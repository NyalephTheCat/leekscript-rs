//! Scalar replacement: a fixed-size array read and written only at literal indexes becomes one
//! variable per element.
//!
//! `var a = [x, y, z]` whose every use is `a[0]`, `a[1]` or `a[2]` (reads, assignments,
//! compound assignments, increments) becomes `var a_0 = x, a_1 = y, a_2 = z`, the uses `a_0`,
//! …: an array access costs one operation more than a variable's (leekwars-bloom
//! `docs/bench.md` Q8), and the array's allocation goes. With [`crate::unroll`], loops over
//! such arrays keep their source form.
//!
//! `Array<integer>`, `Array<real>` and `Array<boolean>` arrays become variables of the
//! element type when every value written to them (the initialiser's included) has exactly that
//! static type (no conversion on either side); `+=`, `-=`, `*=` and, on integers, the bitwise
//! and `\=`, `%=` updates and `++`/`--` keep it.
//!
//! Conditions: an untyped, `Array` (no element type) or typed array as above, global declared
//! once in the program, or local declared once in its function (or method, or the top-level
//! code) and not naming a global, function or class; its
//! initialiser an array literal of at most [`MAX_ELEMENTS`] elements; every use indexes it
//! with an integer literal in range (not `?[`), and updates it in place (`+=`, `++`, …) only
//! where its static type is integer, real or boolean (the bitwise updates anywhere); a local is not used in a lambda or function
//! expression, nor (at top level) in a function or class. Not in strict mode (a variable
//! initialised with an integer would become an integer variable), nor in programs measuring
//! their RAM. The new variables are untyped.

use std::collections::{HashMap, HashSet};

use leekscript_analysis::{Analysis, NodeId, Type};
use leekscript_syntax::ast::*;

use crate::print::{PrintOptions, print_program};
use crate::visit::*;

/// Largest array replaced.
pub const MAX_ELEMENTS: usize = 64;

/// Replaces the arrays of `program`; returns how many.
///
/// `a` is the analysis of `program` as it is: the static types of the elements updated in
/// place.
pub fn run(program: &mut Program, a: &Analysis, strict: bool) -> usize {
    if strict || crate::shake::measures_ram(program) {
        return 0;
    }
    let mut taken = words(program);
    let census = || Census {
        types: Some(&a.types),
        ..Census::default()
    };
    // The whole program: globals, and the names a local may not shadow.
    let mut whole = census();
    whole.listed(&program.statements);
    for s in &mut program.statements {
        whole.inner = matches!(s.kind, StmtKind::Function(_) | StmtKind::Class(_));
        whole.visit_stmt(s);
    }
    whole.finish();
    let globals = pick(&whole, true, |_| true, &mut taken);
    let mut n = globals.len();
    if !globals.is_empty() {
        let mut r = Replace { names: &globals };
        r.list(&mut program.statements);
        walk_program(&mut r, program);
    }
    let local = |c: &Census, name: &str| !whole.outer.contains(name) && c.uses.contains_key(name);
    // The top-level code: its locals may not be seen by functions.
    {
        let mut c = census();
        let top = |s: &Stmt| !matches!(s.kind, StmtKind::Function(_) | StmtKind::Class(_));
        let stmts: Vec<Stmt> = program
            .statements
            .iter()
            .filter(|s| top(s))
            .cloned()
            .collect();
        c.listed(&stmts);
        for s in &mut program.statements {
            if top(s) {
                c.visit_stmt(s);
            }
        }
        c.finish();
        let names = pick(
            &c,
            false,
            |name| local(&c, name) && !whole.uses.get(name).is_some_and(|u| u.in_function),
            &mut taken,
        );
        if !names.is_empty() {
            n += names.len();
            let mut r = Replace { names: &names };
            r.list(&mut program.statements);
            for s in &mut program.statements {
                if top(s) {
                    r.visit_stmt(s);
                }
            }
        }
    }
    let mut body = |params: &mut Vec<Param>, body: &mut Block, taken: &mut HashSet<String>| {
        let mut c = census();
        for p in params.iter_mut() {
            c.visit_param(p);
        }
        c.visit_block(body);
        c.finish();
        let names = pick(&c, false, |name| local(&c, name), taken);
        if !names.is_empty() {
            n += names.len();
            Replace { names: &names }.visit_block(body);
        }
    };
    for s in &mut program.statements {
        match &mut s.kind {
            StmtKind::Function(f) => body(&mut f.params, &mut f.body, &mut taken),
            StmtKind::Class(c) => {
                for m in &mut c.members {
                    if let MemberKind::Method {
                        params, body: b, ..
                    }
                    | MemberKind::Constructor { params, body: b } = &mut m.kind
                    {
                        body(params, b, &mut taken);
                    }
                }
            }
            _ => {}
        }
    }
    n
}

/// The arrays of `c` to replace (globals or locals), with their new names.
fn pick(
    c: &Census,
    global: bool,
    extra: impl Fn(&str) -> bool,
    taken: &mut HashSet<String>,
) -> HashMap<String, Split> {
    let mut names = HashMap::new();
    let mut sorted: Vec<_> = c.candidates.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    for (name, cand) in sorted {
        let Some(u) = c.uses.get(name) else {
            continue;
        };
        let ok = cand.global == global
            && c.decls.get(name) == Some(&1)
            && u.bad == 0
            && (global || !u.in_lambda)
            && extra(name);
        if !ok {
            continue;
        }
        let mut sep = "_".to_string();
        let fresh = loop {
            let v: Vec<String> = (0..cand.len).map(|i| format!("{name}{sep}{i}")).collect();
            if v.iter().all(|n| !taken.contains(n)) {
                break v;
            }
            sep.push('_');
        };
        taken.extend(fresh.iter().cloned());
        names.insert(
            name.clone(),
            Split {
                names: fresh,
                elem: cand.elem.as_ref().map(|(t, _)| t.clone()),
            },
        );
    }
    names
}

/// Every word of the printed program: the names a new variable may not take.
pub(crate) fn words(program: &Program) -> HashSet<String> {
    let text = print_program(
        program,
        &PrintOptions {
            version: leekscript_syntax::Version::V5,
        },
    )
    .map(|p| p.text)
    .unwrap_or_default();
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

struct Candidate {
    len: usize,
    global: bool,
    /// The element type of a typed array.
    elem: Option<(TypeExpr, Type)>,
}

/// A write to an element: the array, the operator (`None`: `++`/`--`), the value's type.
struct Write {
    name: String,
    op: Option<BinaryOp>,
    ty: Option<Type>,
}

#[derive(Default)]
struct Uses {
    /// Uses other than a literal in-range index.
    bad: usize,
    in_lambda: bool,
    in_function: bool,
}

#[derive(Default)]
struct Census<'a> {
    /// Static types (by node).
    types: Option<&'a HashMap<NodeId, Type>>,
    decls: HashMap<String, usize>,
    candidates: HashMap<String, Candidate>,
    /// Literal indexes seen, by name (checked against the length at the end).
    indexes: Vec<(String, i64)>,
    uses: HashMap<String, Uses>,
    /// Inside a function or class declaration.
    inner: bool,
    lambdas: usize,
    listed: HashSet<String>,
    /// Names of globals, functions and classes.
    outer: HashSet<String>,
    writes: Vec<Write>,
}

/// The literal elements' count of an array initialiser fit for replacement.
fn array_len(init: Option<&Expr>) -> Option<usize> {
    match &init?.kind {
        ExprKind::Array(items) if !items.is_empty() && items.len() <= MAX_ELEMENTS => {
            Some(items.len())
        }
        _ => None,
    }
}

/// `Array` without an element type: `Some(None)`; `Array<integer>`, `Array<real>`,
/// `Array<boolean>`: `Some(Some(…))` (the values written to them are checked).
fn array_type(t: &TypeExpr) -> Option<Option<(TypeExpr, Type)>> {
    match &t.kind {
        TypeKind::Array(None) => Some(None),
        TypeKind::Array(Some(e)) => {
            let ty = match &e.kind {
                TypeKind::Named(n) if n == "integer" => Type::Int,
                TypeKind::Named(n) if n == "real" => Type::Real,
                TypeKind::Named(n) if n == "boolean" => Type::Bool,
                _ => return None,
            };
            Some(Some(((**e).clone(), ty)))
        }
        _ => None,
    }
}

/// Whether `op` on an element of type `elem` with a value of type `elem` gives `elem`.
fn keeps(op: Option<BinaryOp>, elem: &Type) -> bool {
    use BinaryOp::*;
    matches!(
        (op, elem),
        (Some(Assign), _)
            | (None, Type::Int)
            | (
                Some(AddAssign | SubAssign | MulAssign),
                Type::Int | Type::Real
            )
            | (Some(DivAssign), Type::Real)
            | (
                Some(
                    BitAndAssign
                        | BitOrAssign
                        | BitXorAssign
                        | ShlAssign
                        | ShrAssign
                        | UShrAssign
                        | IntDivAssign
                        | ModAssign
                ),
                Type::Int
            )
    )
}

fn literal_index(e: &Expr) -> Option<i64> {
    match &e.kind {
        ExprKind::Number(NumberLit {
            value: NumberValue::Integer(i),
            ..
        }) => Some(*i),
        ExprKind::Paren(x) => literal_index(x),
        _ => None,
    }
}

impl Census<'_> {
    fn declare(&mut self, name: &str) {
        *self.decls.entry(name.to_string()).or_default() += 1;
    }

    /// `name`, an array of `len` literal elements (`init`), may be replaced.
    fn candidate(
        &mut self,
        name: &str,
        init: Option<&Expr>,
        len: usize,
        global: bool,
        elem: &Option<(TypeExpr, Type)>,
    ) {
        if let (
            Some(_),
            Some(Expr {
                kind: ExprKind::Array(values),
                ..
            }),
        ) = (elem, init)
        {
            for v in values {
                self.writes.push(Write {
                    name: name.to_string(),
                    op: Some(BinaryOp::Assign),
                    ty: self.type_of(v),
                });
            }
        }
        self.candidates.insert(
            name.to_string(),
            Candidate {
                len,
                global,
                elem: elem.clone(),
            },
        );
    }

    fn type_of(&self, e: &Expr) -> Option<Type> {
        self.types.and_then(|ts| ts.get(&NodeId::of(e))).cloned()
    }

    fn use_(&mut self, name: &str, good: bool) {
        let u = self.uses.entry(name.to_string()).or_default();
        if !good {
            u.bad += 1;
        }
        u.in_lambda |= self.lambdas > 0;
        u.in_function |= self.inner;
    }

    /// Declarations directly in a statement list (the ones [`Replace`] can split).
    fn listed(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            let items = match &s.kind {
                StmtKind::Var(d) => &d.items,
                StmtKind::Global(g) => &g.items,
                _ => continue,
            };
            self.listed
                .extend(items.iter().map(|i| i.name.name.clone()));
        }
    }

    fn finish(&mut self) {
        let listed = std::mem::take(&mut self.listed);
        self.candidates.retain(|n, _| listed.contains(n));
        for w in std::mem::take(&mut self.writes) {
            if let Some(Candidate {
                elem: Some((_, elem)),
                ..
            }) = self.candidates.get(&w.name)
            {
                let ok = keeps(w.op, elem) && (w.op.is_none() || w.ty.as_ref() == Some(elem));
                if !ok {
                    self.uses.entry(w.name).or_default().bad += 1;
                }
            }
        }
        for (name, i) in std::mem::take(&mut self.indexes) {
            let len = self.candidates.get(&name).map_or(0, |c| c.len);
            if i < 0 || i as usize >= len {
                self.uses.entry(name).or_default().bad += 1;
            }
        }
    }
}

impl VisitMut for Census<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &s.kind {
            StmtKind::Var(d) => {
                let fits = match &d.kind {
                    DeclKind::Var(_) => Some(None),
                    DeclKind::Typed(t) => array_type(t),
                };
                for i in &d.items {
                    self.declare(&i.name.name);
                    if let Some(elem) = &fits
                        && self.lambdas == 0
                        && let Some(len) = array_len(i.init.as_ref())
                    {
                        self.candidate(&i.name.name, i.init.as_ref(), len, false, elem);
                    }
                }
            }
            StmtKind::Global(g) => {
                let fits = match &g.ty {
                    None => Some(None),
                    Some(t) => array_type(t),
                };
                for i in &g.items {
                    self.declare(&i.name.name);
                    self.outer.insert(i.name.name.clone());
                    if let Some(elem) = &fits
                        && let Some(len) = array_len(i.init.as_ref())
                    {
                        self.candidate(&i.name.name, i.init.as_ref(), len, true, elem);
                    }
                }
            }
            StmtKind::Function(f) => {
                self.declare(&f.name.name);
                self.outer.insert(f.name.name.clone());
            }
            StmtKind::Class(c) => {
                self.declare(&c.name.name);
                self.outer.insert(c.name.name.clone());
            }
            StmtKind::ForIn(f) => {
                if let Some(k) = &f.key {
                    self.declare(&k.name.name);
                }
                self.declare(&f.value.name.name);
            }
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_param(&mut self, p: &mut Param) {
        self.declare(&p.name.name);
        walk_param(self, p);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        // Updates in place (`+=`, `++`, …) behave alike on an element and a variable for
        // numbers and booleans only: `+=` on an array variable appends to the array where the
        // element gets a new one; a big integer variable's `++` costs more. The bitwise ones
        // (`|=`, `&=`, `^=`, shifts) compute the same operator either way, whatever the values.
        let updated = match &e.kind {
            ExprKind::Binary { op, left, .. }
                if op.is_assignment()
                    && !matches!(
                        op,
                        BinaryOp::Assign
                            | BinaryOp::BitOrAssign
                            | BinaryOp::BitAndAssign
                            | BinaryOp::BitXorAssign
                            | BinaryOp::ShlAssign
                            | BinaryOp::ShrAssign
                            | BinaryOp::UShrAssign
                    ) =>
            {
                Some(&**left)
            }
            ExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec,
                operand,
                ..
            }
            | ExprKind::Postfix { operand, .. } => Some(&**operand),
            _ => None,
        };
        // Values written to elements (checked against typed arrays' element type).
        match &e.kind {
            ExprKind::Binary {
                op, left, right, ..
            } if op.is_assignment() => {
                if let ExprKind::Index { target, .. } = &left.kind
                    && let ExprKind::Ident(n) = &target.kind
                {
                    let w = Write {
                        name: n.clone(),
                        op: Some(*op),
                        ty: self.type_of(right),
                    };
                    self.writes.push(w);
                }
            }
            ExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec,
                operand,
                ..
            }
            | ExprKind::Postfix { operand, .. } => {
                if let ExprKind::Index { target, .. } = &operand.kind
                    && let ExprKind::Ident(n) = &target.kind
                {
                    self.writes.push(Write {
                        name: n.clone(),
                        op: None,
                        ty: None,
                    });
                }
            }
            _ => {}
        }
        if let Some(t) = updated
            && let ExprKind::Index { target, .. } = &t.kind
            && let ExprKind::Ident(n) = &target.kind
        {
            let scalar = self
                .types
                .and_then(|ts| ts.get(&NodeId::of(t)))
                .is_some_and(|ty| matches!(ty, Type::Int | Type::Real | Type::Bool));
            if !scalar {
                let n = n.clone();
                self.use_(&n, false);
            }
        }
        match &mut e.kind {
            ExprKind::Index {
                target,
                index,
                optional: false,
            } if matches!(target.kind, ExprKind::Ident(_)) && literal_index(index).is_some() => {
                let ExprKind::Ident(n) = &target.kind else {
                    unreachable!()
                };
                let (n, i) = (n.clone(), literal_index(index).expect("literal"));
                self.use_(&n, true);
                self.indexes.push((n, i));
                self.visit_expr(index);
                return;
            }
            ExprKind::Ident(n) => {
                let n = n.clone();
                self.use_(&n, false);
            }
            _ => {}
        }
        let fun = matches!(e.kind, ExprKind::Function(_) | ExprKind::Lambda(_));
        if fun {
            self.lambdas += 1;
        }
        walk_expr(self, e);
        if fun {
            self.lambdas -= 1;
        }
    }

    fn visit_block(&mut self, b: &mut Block) {
        self.listed(&b.statements);
        walk_block(self, b);
    }
}

/// An array's new variables, and their type (a typed array's element type).
struct Split {
    names: Vec<String>,
    elem: Option<TypeExpr>,
}

struct Replace<'a> {
    names: &'a HashMap<String, Split>,
}

impl Replace<'_> {
    /// Splits the declarations of the replaced arrays in `stmts`.
    fn list(&mut self, stmts: &mut Vec<Stmt>) {
        let hit = |s: &Stmt| match &s.kind {
            StmtKind::Var(d) => d
                .items
                .iter()
                .any(|i| self.names.contains_key(&i.name.name)),
            StmtKind::Global(g) => g
                .items
                .iter()
                .any(|i| self.names.contains_key(&i.name.name)),
            _ => false,
        };
        if !stmts.iter().any(hit) {
            return;
        }
        let mut out = Vec::with_capacity(stmts.len());
        for s in stmts.drain(..) {
            if !hit(&s) {
                out.push(s);
                continue;
            }
            let span = s.span;
            match s.kind {
                StmtKind::Var(d) => {
                    for item in d.items {
                        let (kind, items) = match self.split(&item) {
                            Some((items, Some(t))) => (DeclKind::Typed(t), items),
                            Some((items, None)) => (DeclKind::Var(span), items),
                            None => (d.kind.clone(), vec![item]),
                        };
                        out.push(Stmt {
                            kind: StmtKind::Var(VarDecl {
                                annotations: d.annotations.clone(),
                                kind,
                                items,
                            }),
                            span,
                        });
                    }
                }
                StmtKind::Global(g) => {
                    for item in g.items {
                        let (ty, items) = match self.split(&item) {
                            Some((items, t)) => (t, items),
                            None => (g.ty.clone(), vec![item]),
                        };
                        out.push(Stmt {
                            kind: StmtKind::Global(GlobalDecl {
                                annotations: g.annotations.clone(),
                                ty,
                                items,
                            }),
                            span,
                        });
                    }
                }
                _ => unreachable!(),
            }
        }
        *stmts = out;
    }

    /// The variables replacing `item`, and their type.
    fn split(&self, item: &VarItem) -> Option<(Vec<VarItem>, Option<TypeExpr>)> {
        let split = self.names.get(&item.name.name)?;
        let fresh = &split.names;
        let Some(Expr {
            kind: ExprKind::Array(values),
            ..
        }) = &item.init
        else {
            unreachable!("a replaced array has an array literal initialiser")
        };
        Some((
            fresh
                .iter()
                .zip(values)
                .map(|(n, v)| VarItem {
                    name: Ident {
                        name: n.clone(),
                        span: item.name.span,
                    },
                    init: Some(v.clone()),
                    span: item.span,
                })
                .collect(),
            split.elem.clone(),
        ))
    }
}

impl VisitMut for Replace<'_> {
    fn visit_block(&mut self, b: &mut Block) {
        self.list(&mut b.statements);
        walk_block(self, b);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Index { target, index, .. } = &e.kind
            && let ExprKind::Ident(n) = &target.kind
            && let Some(split) = self.names.get(n)
        {
            let i = literal_index(index).expect("checked by the census") as usize;
            *e = Expr {
                kind: ExprKind::Ident(split.names[i].clone()),
                span: e.span,
            };
            return;
        }
        walk_expr(self, e);
    }
}
