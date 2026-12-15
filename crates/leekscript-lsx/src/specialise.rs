//! Functions specialised for the literal arguments they are called with.
//!
//! A call `f(2, x)` of a top-level function whose parameter receives a literal (boolean,
//! integer, string, `null`) gets its own copy `f__lsxS1(x)` with the parameter replaced by the
//! literal, then folded (the [`crate::define`] folding: `if`, ternaries, `&&`, `||`,
//! comparisons on literals). The copy is kept only when folding removed some of its branches:
//! a removed `if` saves its condition every call; otherwise the call stays as it was.
//!
//! A parameter is substituted when it is never assigned nor redeclared in the body, has no
//! default nor `@`, and is untyped or typed like the literal (`integer`, `string`, `boolean`;
//! `null` only untyped), so no conversion is skipped. Specialised bodies are specialised in
//! turn (recursive calls with the same literals reach the copy). At most
//! [`MAX_PER_FUNCTION`] copies per function.

use std::collections::{HashMap, HashSet};

use leekscript_syntax::Program;
use leekscript_syntax::ast::*;

use crate::define::{Lit, fold_block, lit};
use crate::visit::{VisitMut, walk_expr, walk_program, walk_stmt};

/// Copies per function at most.
pub const MAX_PER_FUNCTION: usize = 8;
const MAX_ROUNDS: usize = 4;

/// Specialises the calls of `program`; the number of copies made.
pub fn run(program: &mut Program) -> usize {
    let mut made = 0;
    // (function, literal per parameter) → copy name, or None when useless.
    let mut known: HashMap<(String, Vec<Option<LitKey>>), Option<Copy>> = HashMap::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for _ in 0..MAX_ROUNDS {
        let functions: HashMap<String, FunctionDecl> = program
            .statements
            .iter()
            .filter_map(|s| match &s.kind {
                StmtKind::Function(f) if eligible(f) => Some((f.name.name.clone(), (**f).clone())),
                _ => None,
            })
            .collect();
        if functions.is_empty() {
            return made;
        }
        let substitutable: HashMap<String, Vec<bool>> = functions
            .iter()
            .map(|(n, f)| (n.clone(), substitutable(f)))
            .collect();
        let mut calls = Calls {
            functions: &functions,
            substitutable: &substitutable,
            known: &mut known,
            counts: &mut counts,
            new: Vec::new(),
        };
        walk_program(&mut calls, program);
        let new = calls.new;
        if new.is_empty() {
            break;
        }
        made += new.len();
        // Each copy after its original.
        let mut by_origin: HashMap<String, Vec<FunctionDecl>> = HashMap::new();
        for (origin, f) in new {
            by_origin.entry(origin).or_default().push(f);
        }
        let old = std::mem::take(&mut program.statements);
        for s in old {
            let origin = match &s.kind {
                StmtKind::Function(f) => Some(f.name.name.clone()),
                _ => None,
            };
            let span = s.span;
            program.statements.push(s);
            if let Some(o) = origin
                && let Some(copies) = by_origin.remove(&o)
            {
                for f in copies {
                    program.statements.push(Stmt {
                        kind: StmtKind::Function(Box::new(f)),
                        span,
                    });
                }
            }
        }
    }
    made
}

/// Removes the copies nothing refers to any more (inlined, or reached only from removed
/// copies), until none is left.
pub fn remove_unused(program: &mut Program) {
    struct Refs(HashSet<String>);
    impl VisitMut for Refs {
        fn visit_expr(&mut self, e: &mut Expr) {
            if let ExprKind::Ident(n) = &e.kind {
                self.0.insert(n.clone());
            }
            walk_expr(self, e);
        }
    }
    loop {
        let mut refs = Refs(HashSet::new());
        walk_program(&mut refs, program);
        let before = program.statements.len();
        program.statements.retain(|s| match &s.kind {
            StmtKind::Function(f) => {
                !f.name.name.contains("__lsxS") || refs.0.contains(&f.name.name)
            }
            _ => true,
        });
        if program.statements.len() == before {
            return;
        }
    }
}

/// A literal as a map key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum LitKey {
    Bool(bool),
    Int(i64),
    Str(String),
    Null,
}

fn key_of(e: &Expr) -> Option<LitKey> {
    Some(match lit(e)? {
        Lit::Bool(b) => LitKey::Bool(b),
        Lit::Int(i) => LitKey::Int(i),
        Lit::Str(s) => LitKey::Str(s),
        Lit::Null => LitKey::Null,
    })
}

fn eligible(f: &FunctionDecl) -> bool {
    f.type_params.is_empty()
        && !f.params.is_empty()
        && f.params
            .iter()
            .all(|p| p.default.is_none() && p.reference.is_none())
}

/// Per parameter: never assigned nor redeclared in the body.
fn substitutable(f: &FunctionDecl) -> Vec<bool> {
    let mut v = Names::default();
    let mut body = f.body.clone();
    for s in &mut body.statements {
        v.visit_stmt(s);
    }
    f.params
        .iter()
        .map(|p| !v.assigned.contains(&p.name.name) && !v.declared.contains(&p.name.name))
        .collect()
}

/// Whether a literal may replace a parameter of type `ty` without a conversion.
fn fits(ty: Option<&TypeExpr>, k: &LitKey) -> bool {
    let Some(t) = ty else {
        return true;
    };
    let TypeKind::Named(n) = &t.kind else {
        return false;
    };
    matches!(
        (n.as_str(), k),
        ("integer", LitKey::Int(_)) | ("string", LitKey::Str(_)) | ("boolean", LitKey::Bool(_))
    )
}

#[derive(Default)]
struct Names {
    assigned: HashSet<String>,
    declared: HashSet<String>,
}

impl VisitMut for Names {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &s.kind {
            StmtKind::Var(d) => {
                for i in &d.items {
                    self.declared.insert(i.name.name.clone());
                }
            }
            StmtKind::Function(f) => {
                self.declared.insert(f.name.name.clone());
                for p in &f.params {
                    self.declared.insert(p.name.name.clone());
                }
            }
            StmtKind::For(_) | StmtKind::ForIn(_) | StmtKind::ForIt(_) => {
                // Loop variables are declarations or assignments: both exclude the name.
                let mut text = Vec::new();
                collect_for_names(s, &mut text);
                self.declared.extend(text);
            }
            _ => {}
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        match &e.kind {
            ExprKind::Binary { op, left, .. } if op.is_assignment() => {
                if let ExprKind::Ident(n) = &left.kind {
                    self.assigned.insert(n.clone());
                }
            }
            ExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::Ref,
                operand,
                ..
            }
            | ExprKind::Postfix {
                op: PostfixOp::Inc | PostfixOp::Dec,
                operand,
                ..
            } => {
                if let ExprKind::Ident(n) = &operand.kind {
                    self.assigned.insert(n.clone());
                }
            }
            ExprKind::Lambda(l) => {
                for p in &l.params {
                    self.declared.insert(p.name.name.clone());
                }
            }
            ExprKind::Function(f) => {
                for p in &f.params {
                    self.declared.insert(p.name.name.clone());
                }
            }
            _ => {}
        }
        walk_expr(self, e);
    }
}

fn collect_for_names(s: &Stmt, out: &mut Vec<String>) {
    match &s.kind {
        StmtKind::ForIn(f) => {
            out.push(f.value.name.name.clone());
            if let Some(k) = &f.key {
                out.push(k.name.name.clone());
            }
        }
        StmtKind::ForIt(_) => out.push("it".into()),
        StmtKind::For(f) => out.push(f.binding.name.name.clone()),
        _ => {}
    }
}

/// Counts the branches folding may remove.
#[derive(Default)]
struct Branches(usize);

impl VisitMut for Branches {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if matches!(s.kind, StmtKind::If(_)) {
            self.0 += 1;
        }
        walk_stmt(self, s);
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        if matches!(
            e.kind,
            ExprKind::Ternary { .. }
                | ExprKind::Binary {
                    op: BinaryOp::And | BinaryOp::Or,
                    ..
                }
        ) {
            self.0 += 1;
        }
        walk_expr(self, e);
    }
}

fn branches(b: &Block) -> usize {
    let mut c = Branches::default();
    let mut b = b.clone();
    for s in &mut b.statements {
        c.visit_stmt(s);
    }
    c.0
}

/// Parameters replaced by literals.
struct Subst<'a>(&'a HashMap<String, Expr>);

impl VisitMut for Subst<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        if let ExprKind::Ident(n) = &e.kind
            && let Some(v) = self.0.get(n)
        {
            *e = Expr {
                kind: v.kind.clone(),
                span: e.span,
            };
            return;
        }
        walk_expr(self, e);
    }
}

/// `f` with the parameters keyed in `keys` replaced by their arguments, folded; and its
/// branch count.
fn specialised(f: &FunctionDecl, keys: &[Option<LitKey>], args: &[Expr]) -> (FunctionDecl, usize) {
    let mut copy = f.clone();
    let mut values = HashMap::new();
    let mut params = Vec::new();
    for ((p, key), arg) in f.params.iter().zip(keys).zip(args) {
        if key.is_some() {
            values.insert(p.name.name.clone(), arg.clone());
        } else {
            params.push(p.clone());
        }
    }
    copy.params = params;
    let mut sub = Subst(&values);
    for s in &mut copy.body.statements {
        sub.visit_stmt(s);
    }
    fold_block(&mut copy.body);
    let n = branches(&copy.body);
    (copy, n)
}

/// A copy: its name and the parameters it fixes.
type Copy = (String, Vec<Option<LitKey>>);

struct Calls<'a> {
    functions: &'a HashMap<String, FunctionDecl>,
    substitutable: &'a HashMap<String, Vec<bool>>,
    known: &'a mut HashMap<(String, Vec<Option<LitKey>>), Option<Copy>>,
    counts: &'a mut HashMap<String, usize>,
    /// (origin, copy) made in this round.
    new: Vec<(String, FunctionDecl)>,
}

impl Calls<'_> {
    /// The copy for `name` called with literals `keys` (made if worth it): only the
    /// parameters whose literal removes branches are fixed (dropped one by one while the
    /// count stays).
    fn copy_for(&mut self, name: &str, keys: &[Option<LitKey>], args: &[Expr]) -> Option<Copy> {
        let k = (name.to_string(), keys.to_vec());
        if let Some(found) = self.known.get(&k) {
            return found.clone();
        }
        let f = &self.functions[name];
        let before = branches(&f.body);
        let mut used = keys.to_vec();
        let best = specialised(f, &used, args).1;
        let result = if best < before {
            for i in 0..used.len() {
                if used[i].is_none() {
                    continue;
                }
                let mut fewer = used.clone();
                fewer[i] = None;
                if specialised(f, &fewer, args).1 <= best {
                    used = fewer;
                }
            }
            let reduced = (name.to_string(), used.clone());
            match self.known.get(&reduced) {
                Some(Some(c)) => Some(c.clone()),
                _ => {
                    let n = self.counts.entry(name.to_string()).or_default();
                    if *n >= MAX_PER_FUNCTION {
                        None
                    } else {
                        *n += 1;
                        let new_name = format!("{name}__lsxS{n}");
                        let (mut copy, _) = specialised(f, &used, args);
                        copy.name.name = new_name.clone();
                        self.new.push((name.to_string(), copy));
                        let c = (new_name, used.clone());
                        self.known.insert(reduced, Some(c.clone()));
                        Some(c)
                    }
                }
            }
        } else {
            None
        };
        self.known.insert(k, result.clone());
        result
    }
}

impl VisitMut for Calls<'_> {
    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        let ExprKind::Call { callee, args } = &mut e.kind else {
            return;
        };
        let ExprKind::Ident(name) = &callee.kind else {
            return;
        };
        let Some(f) = self.functions.get(name) else {
            return;
        };
        if args.len() != f.params.len() {
            return;
        }
        let subst = &self.substitutable[name];
        let keys: Vec<Option<LitKey>> = f
            .params
            .iter()
            .zip(args.iter())
            .zip(subst)
            .map(|((p, a), ok)| {
                let k = key_of(a)?;
                (*ok && fits(p.ty.as_ref(), &k)).then_some(k)
            })
            .collect();
        if keys.iter().all(Option::is_none) {
            return;
        }
        let name = name.clone();
        let Some((copy, used)) = self.copy_for(&name, &keys, args) else {
            return;
        };
        let kept: Vec<Expr> = std::mem::take(args)
            .into_iter()
            .zip(&used)
            .filter(|(_, k)| k.is_none())
            .map(|(a, _)| a)
            .collect();
        *args = kept;
        callee.kind = ExprKind::Ident(copy);
    }
}
