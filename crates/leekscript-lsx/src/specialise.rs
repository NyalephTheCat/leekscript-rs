//! Functions specialised for the literal arguments they are called with.
//!
//! A call `f(2, x)` of a top-level function or a static method (`C.m(2, x)`, or `m(2, x)`
//! inside `C`) whose parameter receives a literal (boolean, integer, string, `null`) gets its
//! own copy `f__lsxS1(x)` with the parameter replaced by the literal, then folded (the
//! [`crate::define`] folding: `if`, ternaries, `&&`, `||`, comparisons on literals). The copy is
//! kept only when folding removed some of its branches: a removed `if` saves its condition every
//! call; otherwise the call stays as it was.
//!
//! A parameter is substituted when it is never assigned nor redeclared in the body, has no
//! default nor `@`, and is untyped or typed like the literal (`integer`, `string`, `boolean`;
//! `null` only untyped), so no conversion is skipped. Specialised bodies are specialised in
//! turn (recursive calls with the same literals reach the copy). At most
//! [`MAX_PER_FUNCTION`] copies per function. The resolution is by name: an implicit call `m()`
//! inside a class is left alone when a top-level function or a local of the method has the
//! same name.

use std::collections::{HashMap, HashSet};

use leekscript_syntax::Program;
use leekscript_syntax::ast::*;

use crate::define::{Lit, fold_block, lit};
use crate::visit::{VisitMut, walk_expr, walk_member, walk_program, walk_stmt};

/// Copies per function at most.
pub const MAX_PER_FUNCTION: usize = 8;
const MAX_ROUNDS: usize = 4;

/// What a call reaches.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Target {
    /// A top-level function.
    Top(String),
    /// A static method: class, name, arity.
    Static(String, String, usize),
}

impl Target {
    fn name(&self) -> &str {
        match self {
            Target::Top(n) | Target::Static(_, n, _) => n,
        }
    }
}

/// A function or static method: what specialising needs.
#[derive(Clone)]
struct Def {
    params: Vec<Param>,
    body: Block,
}

/// Whether annotations keep a function as one: `@memo` (copies would split its cache).
fn single(annotations: &[Annotation]) -> bool {
    annotations.iter().any(|a| a.name.name == "memo")
}

/// The functions and static methods that may be specialised.
fn definitions(program: &Program) -> HashMap<Target, Def> {
    let mut out = HashMap::new();
    for s in &program.statements {
        match &s.kind {
            StmtKind::Function(f)
                if f.type_params.is_empty() && eligible(&f.params) && !single(&f.annotations) =>
            {
                out.insert(
                    Target::Top(f.name.name.clone()),
                    Def {
                        params: f.params.clone(),
                        body: f.body.clone(),
                    },
                );
            }
            StmtKind::Class(c) => {
                for m in &c.members {
                    if let MemberKind::Method {
                        name,
                        params,
                        guard: None,
                        body,
                        ..
                    } = &m.kind
                        && m.static_span.is_some()
                        && eligible(params)
                        && !single(&m.annotations)
                    {
                        out.insert(
                            Target::Static(c.name.name.clone(), name.name.clone(), params.len()),
                            Def {
                                params: params.clone(),
                                body: body.clone(),
                            },
                        );
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Specialises the calls of `program`; the number of copies made.
pub fn run(program: &mut Program) -> usize {
    let mut made = 0;
    // (target, literal per parameter) → copy name, or None when useless.
    let mut known: HashMap<(Target, Vec<Option<LitKey>>), Option<Copy>> = HashMap::new();
    let mut counts: HashMap<Target, usize> = HashMap::new();
    let tops: HashSet<String> = program
        .statements
        .iter()
        .filter_map(|s| match &s.kind {
            StmtKind::Function(f) => Some(f.name.name.clone()),
            _ => None,
        })
        .collect();
    let classes: HashMap<String, HashSet<String>> = program
        .statements
        .iter()
        .filter_map(|s| match &s.kind {
            StmtKind::Class(c) => Some((
                c.name.name.clone(),
                c.members
                    .iter()
                    .filter_map(|m| match &m.kind {
                        MemberKind::Method { name, .. } => Some(name.name.clone()),
                        MemberKind::Field { name, .. } => Some(name.name.clone()),
                        MemberKind::Constructor { .. } => None,
                    })
                    .collect(),
            )),
            _ => None,
        })
        .collect();
    for _ in 0..MAX_ROUNDS {
        let functions = definitions(program);
        if functions.is_empty() {
            return made;
        }
        let substitutable: HashMap<Target, Vec<bool>> = functions
            .iter()
            .map(|(n, f)| (n.clone(), substitutable(f)))
            .collect();
        let mut calls = Calls {
            functions: &functions,
            substitutable: &substitutable,
            known: &mut known,
            counts: &mut counts,
            tops: &tops,
            classes: &classes,
            class: None,
            locals: HashSet::new(),
            new: Vec::new(),
        };
        walk_program(&mut calls, program);
        let new = calls.new;
        if new.is_empty() {
            break;
        }
        made += new.len();
        insert_copies(program, new);
    }
    made
}

/// Places each copy after its original.
fn insert_copies(program: &mut Program, new: Vec<(Target, String, Def)>) {
    let mut by_origin: HashMap<Target, Vec<(String, Def)>> = HashMap::new();
    for (origin, name, f) in new {
        by_origin.entry(origin).or_default().push((name, f));
    }
    let old = std::mem::take(&mut program.statements);
    for mut s in old {
        let span = s.span;
        let mut after = Vec::new();
        match &mut s.kind {
            StmtKind::Function(f) => {
                if let Some(copies) = by_origin.remove(&Target::Top(f.name.name.clone())) {
                    for (name, d) in copies {
                        let mut g = (**f).clone();
                        g.name.name = name;
                        g.params = d.params;
                        g.body = d.body;
                        after.push(Stmt {
                            kind: StmtKind::Function(Box::new(g)),
                            span,
                        });
                    }
                }
            }
            StmtKind::Class(c) => {
                let members = std::mem::take(&mut c.members);
                for m in members {
                    let target = match &m.kind {
                        MemberKind::Method { name, params, .. } if m.static_span.is_some() => Some(
                            Target::Static(c.name.name.clone(), name.name.clone(), params.len()),
                        ),
                        _ => None,
                    };
                    let copies = target.and_then(|t| by_origin.remove(&t));
                    let original = m.clone();
                    c.members.push(m);
                    for (new_name, d) in copies.into_iter().flatten() {
                        let mut g = original.clone();
                        if let MemberKind::Method {
                            name, params, body, ..
                        } = &mut g.kind
                        {
                            name.name = new_name;
                            *params = d.params;
                            *body = d.body;
                        }
                        c.members.push(g);
                    }
                }
            }
            _ => {}
        }
        program.statements.push(s);
        program.statements.extend(after);
    }
}

/// Removes the copies nothing refers to any more (inlined, or reached only from removed
/// copies), until none is left.
pub fn remove_unused(program: &mut Program) {
    struct Refs(HashSet<String>);
    impl VisitMut for Refs {
        fn visit_expr(&mut self, e: &mut Expr) {
            match &e.kind {
                ExprKind::Ident(n) => {
                    self.0.insert(n.clone());
                }
                ExprKind::Member { name, .. } => {
                    self.0.insert(name.name.clone());
                }
                _ => {}
            }
            walk_expr(self, e);
        }
    }
    let copy = |n: &str| n.contains("__lsxS");
    loop {
        let mut refs = Refs(HashSet::new());
        walk_program(&mut refs, program);
        let mut removed = false;
        program.statements.retain(|s| match &s.kind {
            StmtKind::Function(f) if copy(&f.name.name) && !refs.0.contains(&f.name.name) => {
                removed = true;
                false
            }
            _ => true,
        });
        for s in &mut program.statements {
            if let StmtKind::Class(c) = &mut s.kind {
                c.members.retain(|m| match &m.kind {
                    MemberKind::Method { name, .. }
                        if copy(&name.name) && !refs.0.contains(&name.name) =>
                    {
                        removed = true;
                        false
                    }
                    _ => true,
                });
            }
        }
        if !removed {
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

fn eligible(params: &[Param]) -> bool {
    !params.is_empty()
        && params
            .iter()
            .all(|p| p.default.is_none() && p.reference.is_none())
}

/// Names assigned and declared in a body.
fn names(body: &Block) -> Names {
    let mut v = Names::default();
    let mut body = body.clone();
    for s in &mut body.statements {
        v.visit_stmt(s);
    }
    v
}

/// Per parameter: never assigned nor redeclared in the body.
fn substitutable(f: &Def) -> Vec<bool> {
    let v = names(&f.body);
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

/// The body of `f` with the parameters keyed in `keys` replaced by their arguments, folded;
/// the parameters left and its branch count.
fn specialised(f: &Def, keys: &[Option<LitKey>], args: &[Expr]) -> (Def, usize) {
    let mut body = f.body.clone();
    let mut values = HashMap::new();
    let mut params = Vec::new();
    for ((p, key), arg) in f.params.iter().zip(keys).zip(args) {
        if key.is_some() {
            values.insert(p.name.name.clone(), arg.clone());
        } else {
            params.push(p.clone());
        }
    }
    let mut sub = Subst(&values);
    for s in &mut body.statements {
        sub.visit_stmt(s);
    }
    fold_block(&mut body);
    let n = branches(&body);
    (Def { params, body }, n)
}

/// A copy: its name and the parameters it fixes.
type Copy = (String, Vec<Option<LitKey>>);

struct Calls<'a> {
    functions: &'a HashMap<Target, Def>,
    substitutable: &'a HashMap<Target, Vec<bool>>,
    known: &'a mut HashMap<(Target, Vec<Option<LitKey>>), Option<Copy>>,
    counts: &'a mut HashMap<Target, usize>,
    /// Top-level function names.
    tops: &'a HashSet<String>,
    /// Class → member names.
    classes: &'a HashMap<String, HashSet<String>>,
    /// The class around.
    class: Option<String>,
    /// Names declared in the member around (parameters included).
    locals: HashSet<String>,
    /// (origin, copy name, copy) made in this round.
    new: Vec<(Target, String, Def)>,
}

impl Calls<'_> {
    /// The copy for `target` called with literals `keys` (made if worth it): only the
    /// parameters whose literal removes branches are fixed (dropped one by one while the
    /// count stays).
    fn copy_for(
        &mut self,
        target: &Target,
        keys: &[Option<LitKey>],
        args: &[Expr],
    ) -> Option<Copy> {
        let k = (target.clone(), keys.to_vec());
        if let Some(found) = self.known.get(&k) {
            return found.clone();
        }
        let f = &self.functions[target];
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
            let reduced = (target.clone(), used.clone());
            match self.known.get(&reduced) {
                Some(Some(c)) => Some(c.clone()),
                _ => {
                    let n = self.counts.entry(target.clone()).or_default();
                    if *n >= MAX_PER_FUNCTION {
                        None
                    } else {
                        *n += 1;
                        let new_name = format!("{}__lsxS{n}", target.name());
                        let (copy, _) = specialised(f, &used, args);
                        self.new.push((target.clone(), new_name.clone(), copy));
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

    /// What a call's callee reaches.
    fn target(&self, callee: &Expr, arity: usize) -> Option<Target> {
        match &callee.kind {
            ExprKind::Ident(name) => {
                if self.locals.contains(name) {
                    return None;
                }
                let own = self
                    .class
                    .as_ref()
                    .filter(|c| self.classes[*c].contains(name));
                match own {
                    // A member of the class around: a static method of it, unless a function
                    // has the same name.
                    Some(c) if !self.tops.contains(name) => {
                        Some(Target::Static(c.clone(), name.clone(), arity))
                    }
                    Some(_) => None,
                    // In a class, the name may be an inherited member.
                    None if self.class.is_some()
                        && self.classes.values().any(|m| m.contains(name)) =>
                    {
                        None
                    }
                    None => Some(Target::Top(name.clone())),
                }
            }
            ExprKind::Member {
                object,
                name,
                optional: false,
            } => match &object.kind {
                ExprKind::Ident(c) if self.classes.contains_key(c) && !self.locals.contains(c) => {
                    Some(Target::Static(c.clone(), name.name.clone(), arity))
                }
                _ => None,
            },
            _ => None,
        }
    }
}

impl VisitMut for Calls<'_> {
    fn visit_stmt(&mut self, s: &mut Stmt) {
        if let StmtKind::Class(c) = &s.kind {
            let saved = self.class.replace(c.name.name.clone());
            walk_stmt(self, s);
            self.class = saved;
            return;
        }
        if let StmtKind::Function(f) = &s.kind {
            let mut v = names(&f.body);
            v.declared
                .extend(f.params.iter().map(|p| p.name.name.clone()));
            let saved = std::mem::replace(&mut self.locals, v.declared);
            walk_stmt(self, s);
            self.locals = saved;
            return;
        }
        walk_stmt(self, s);
    }

    fn visit_member(&mut self, m: &mut ClassMember) {
        let (params, body) = match &m.kind {
            MemberKind::Method { params, body, .. } | MemberKind::Constructor { params, body } => {
                (params.as_slice(), Some(body))
            }
            MemberKind::Field { .. } => (&[][..], None),
        };
        let mut declared: HashSet<String> = params.iter().map(|p| p.name.name.clone()).collect();
        if let Some(b) = body {
            declared.extend(names(b).declared);
        }
        let saved = std::mem::replace(&mut self.locals, declared);
        walk_member(self, m);
        self.locals = saved;
    }

    fn visit_expr(&mut self, e: &mut Expr) {
        walk_expr(self, e);
        let ExprKind::Call { callee, args } = &mut e.kind else {
            return;
        };
        let Some(target) = self.target(callee, args.len()) else {
            return;
        };
        let Some(f) = self.functions.get(&target) else {
            return;
        };
        if args.len() != f.params.len() {
            return;
        }
        let subst = &self.substitutable[&target];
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
        let Some((copy, used)) = self.copy_for(&target, &keys, args) else {
            return;
        };
        let kept: Vec<Expr> = std::mem::take(args)
            .into_iter()
            .zip(&used)
            .filter(|(_, k)| k.is_none())
            .map(|(a, _)| a)
            .collect();
        *args = kept;
        match &mut callee.kind {
            ExprKind::Member { name, .. } => name.name = copy,
            _ => callee.kind = ExprKind::Ident(copy),
        }
    }
}
