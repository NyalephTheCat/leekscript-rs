//! Rough attribution of a profiled AI's operations to language constructs.
//!
//!     cargo run -p leekscript-lsx --example breakdown -- PROFILE.json AI_DIR
//!
//! PROFILE.json is `lab profile --out`; every line's statement costs (operations spec §2) are
//! estimated statically and weighted by the line's hits (loops: by the hits of their body's
//! first statement). Approximate: both branches of `?:`/`&&` are counted, dynamic container and
//! library charges are only partly modelled (array reads 1, writes 2).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use leekscript_syntax::ast::*;
use leekscript_syntax::{ParseOptions, SourceMap, Version, parse_with_includes};

#[derive(Default)]
struct Acc {
    cats: HashMap<&'static str, f64>,
}

impl Acc {
    fn add(&mut self, c: &'static str, n: f64) {
        *self.cats.entry(c).or_default() += n;
    }
}

type Line = (String, u32);

struct Ctx<'a> {
    sources: &'a SourceMap,
    hits: &'a HashMap<Line, f64>,
    classes: &'a HashSet<String>,
    user_fns: &'a HashSet<String>,
    fields: HashSet<String>,
    locals: HashSet<String>,
    acc: Acc,
    /// Per category, per (line) estimate, to compare with the measured self operations.
    per_line: HashMap<Line, f64>,
    /// Fields written outside constructors (any class).
    written: &'a HashSet<String>,
    /// Locals assigned after their declaration in the current function.
    reassigned: HashSet<String>,
    /// Current function (profile name) and its reads per path.
    func: String,
    reads: HashMap<(String, String), f64>,
    /// (function, path, weighted reads, final?)
    paths: Vec<(String, String, String, f64, bool)>,
    in_cond: bool,
    examples: HashMap<&'static str, Vec<(f64, Line)>>,
}

impl Ctx<'_> {
    fn line(&self, off: u32) -> Line {
        let l = self.sources.locate(off as usize);
        (self.sources.files()[l.file].name.clone(), l.pos.line)
    }
    fn hits(&self, off: u32) -> f64 {
        self.hits.get(&self.line(off)).copied().unwrap_or(0.0)
    }

    /// Static and modelled dynamic costs of `e`, by category, times `w`.
    fn cond(&mut self, e: &Expr, w: f64, line: Line) {
        let saved = self.in_cond;
        self.in_cond = true;
        self.expr(e, w, line);
        self.in_cond = saved;
    }

    fn expr(&mut self, e: &Expr, w: f64, line: Line) {
        if w == 0.0 {
            return;
        }
        let saved = self.in_cond;
        if !matches!(&e.kind, ExprKind::Binary { .. } | ExprKind::Paren(_)) {
            self.in_cond = false;
        }
        self.expr_inner(e, w, line);
        self.in_cond = saved;
    }

    fn expr_inner(&mut self, e: &Expr, w: f64, line: Line) {
        let add = |s: &mut Self, c: &'static str, n: f64| {
            s.acc.add(c, n * w);
            *s.per_line.entry(line.clone()).or_default() += n * w;
            s.examples.entry(c).or_default().push((n * w, line.clone()));
        };
        match &e.kind {
            ExprKind::Ident(n) => {
                if self.fields.contains(n) && !self.locals.contains(n) {
                    add(self, "member (implicit field)", 1.0);
                    *self.reads.entry(("this".into(), n.clone())).or_default() += w;
                }
            }
            ExprKind::Member { object, name, .. } => {
                let static_access =
                    matches!(&object.kind, ExprKind::Ident(c) if self.classes.contains(c));
                if !static_access {
                    add(self, "member o.f", 1.0);
                    let base = match &object.kind {
                        ExprKind::This => Some("this".to_string()),
                        ExprKind::Ident(o)
                            if !self.reassigned.contains(o) && !self.fields.contains(o) =>
                        {
                            Some(o.clone())
                        }
                        ExprKind::Ident(o)
                            if self.fields.contains(o) && !self.locals.contains(o) =>
                        {
                            Some(format!("this.{o}"))
                        }
                        _ => None,
                    };
                    if let Some(b) = base {
                        *self.reads.entry((b, name.name.clone())).or_default() += w;
                    }
                }
                self.expr(object, w, line.clone());
            }
            ExprKind::Call { callee, args } => {
                match &callee.kind {
                    ExprKind::Ident(n) if self.user_fns.contains(n) => {
                        add(self, "call: function entry", 1.0)
                    }
                    ExprKind::Ident(n) if self.fields.contains(n) && !self.locals.contains(n) => {}
                    ExprKind::Ident(n) => {
                        let c = leekscript_runtime::stdlib::FUNCTIONS
                            .iter()
                            .find(|f| f.name == n.as_str())
                            .map(|f| f.cost as f64)
                            .unwrap_or(0.0);
                        if c > 0.0 {
                            add(self, "library fixed cost", c);
                        }
                    }
                    ExprKind::Member { object, .. } => {
                        if matches!(&object.kind, ExprKind::Ident(c) if self.classes.contains(c)) {
                            add(self, "call: static method", 1.0);
                        } else {
                            add(self, "call: method (member)", 1.0);
                        }
                        self.expr(object, w, line.clone());
                    }
                    _ => {
                        add(self, "call: function entry", 1.0);
                        self.expr(callee, w, line.clone());
                    }
                }
                for a in args {
                    self.expr(a, w, line.clone());
                }
            }
            ExprKind::Index { target, index, .. } => {
                add(self, "index read", 1.0);
                self.expr(target, w, line.clone());
                self.expr(index, w, line.clone());
            }
            ExprKind::Binary {
                op, left, right, ..
            } => {
                use BinaryOp::*;
                if matches!(op, Ne | StrictNe)
                    && (matches!(right.kind, ExprKind::Null) || matches!(left.kind, ExprKind::Null))
                    && self.in_cond
                {
                    self.acc.add("[!= null in condition]", w);
                }
                let logic = matches!(op, And | Or);
                let saved = self.in_cond;
                if !logic {
                    self.in_cond = false;
                }
                let (c, n): (&'static str, f64) = match op {
                    Mul => ("arith * (2)", 2.0),
                    MulAssign => ("compound assign", 2.0),
                    Div | IntDiv | Mod => ("arith / \\ % (5)", 5.0),
                    DivAssign | IntDivAssign | ModAssign => ("compound assign", 5.0),
                    Pow | PowAssign => ("pow (7)", 7.0),
                    Add | Sub => ("arith + -", 1.0),
                    Lt | Le | Gt | Ge | Eq | Ne | StrictEq | StrictNe | Is | IsNot => {
                        ("compare", 1.0)
                    }
                    Shl | Shr | UShr | BitAnd | BitOr | BitXor => ("bitwise", 1.0),
                    And | Or | Xor => ("logic && ||", 1.0),
                    Assign => ("assign =", 1.0),
                    _ if format!("{op:?}").ends_with("Assign") => ("compound assign", 1.0),
                    _ => ("other op", 1.0),
                };
                add(self, c, n);
                if matches!(op, Assign) {
                    // Writes: an element write costs 2 (its read form is not charged).
                    match &left.kind {
                        ExprKind::Index { target, index, .. } => {
                            add(self, "index write", 2.0);
                            self.expr(target, w, line.clone());
                            self.expr(index, w, line.clone());
                        }
                        _ => self.expr(left, w, line.clone()),
                    }
                    if let ExprKind::Binary {
                        op: o2, left: l2, ..
                    } = &right.kind
                        && !matches!(o2, Assign)
                        && crate_same(left, l2)
                    {
                        add(self, "[x = x op y] (saves 1+)", 0.0);
                        self.examples
                            .entry("[x = x op y] (saves 1+)")
                            .or_default()
                            .push((w, line.clone()));
                        self.acc.add("[x = x op y] count", w);
                    }
                } else if format!("{op:?}").ends_with("Assign")
                    && let ExprKind::Index { target, index, .. } = &left.kind
                {
                    add(self, "index write", 2.0);
                    self.expr(target, w, line.clone());
                    self.expr(index, w, line.clone());
                } else {
                    self.expr(left, w, line.clone());
                }
                self.expr(right, w, line.clone());
                self.in_cond = saved;
            }
            ExprKind::Unary { op, operand, .. } => {
                add(
                    self,
                    if matches!(op, UnaryOp::PreInc | UnaryOp::PreDec) {
                        "++ --"
                    } else {
                        "unary - ! ~"
                    },
                    if matches!(op, UnaryOp::Ref) { 0.0 } else { 1.0 },
                );
                self.expr(operand, w, line.clone());
            }
            ExprKind::Postfix { operand, .. } => {
                add(self, "++ --", 1.0);
                self.expr(operand, w, line.clone());
            }
            ExprKind::Ternary {
                cond,
                then,
                otherwise,
            } => {
                add(self, "ternary", 1.0);
                self.cond(cond, w, line.clone());
                self.expr(then, w * 0.5, line.clone());
                self.expr(otherwise, w * 0.5, line.clone());
            }
            ExprKind::Array(items) => {
                add(self, "container literal", 2.0 * items.len() as f64);
                for i in items {
                    self.expr(i, w, line.clone());
                }
            }
            ExprKind::Paren(x) | ExprKind::Cast { expr: x, .. } => self.expr(x, w, line.clone()),
            ExprKind::Lambda(_) | ExprKind::Function(_) => {}
            _ => {}
        }
    }

    fn begin_fn(&mut self, name: String, body: &Block) {
        self.func = name;
        self.reads.clear();
        let mut a = Assigned::default();
        for s in &body.statements {
            a.stmt(s);
        }
        self.reassigned = a.locals;
    }

    fn end_fn(&mut self) {
        for ((b, f), n) in std::mem::take(&mut self.reads) {
            let fin = !self.written.contains(&f);
            self.paths.push((self.func.clone(), b, f, n, fin));
        }
    }

    fn body(&mut self, b: &Body) {
        match b {
            Body::Block(bl) => self.stmts(&bl.statements),
            Body::Single(s) => self.stmt(s),
            Body::Empty(_) => {}
        }
    }

    fn first_hits(&self, b: &Body) -> f64 {
        match b {
            Body::Block(bl) => bl
                .statements
                .first()
                .map_or(0.0, |s| self.hits(s.span.start)),
            Body::Single(s) => self.hits(s.span.start),
            Body::Empty(_) => 0.0,
        }
    }

    fn stmts(&mut self, ss: &[Stmt]) {
        for s in ss {
            self.stmt(s);
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        let h = self.hits(s.span.start);
        let line = self.line(s.span.start);
        match &s.kind {
            StmtKind::Expr(e) => self.expr(e, h, line.clone()),
            StmtKind::Var(v) => {
                for i in &v.items {
                    self.locals.insert(i.name.name.clone());
                    self.acc.add("declaration", h);
                    *self.per_line.entry(line.clone()).or_default() += h;
                    if let Some(e) = &i.init {
                        self.expr(e, h, line.clone());
                    }
                }
            }
            StmtKind::Return(r) => {
                if let Some(e) = &r.value {
                    self.expr(e, h, line.clone());
                }
            }
            StmtKind::Break | StmtKind::Continue => {
                self.acc.add("break/continue", h);
                *self.per_line.entry(line.clone()).or_default() += h;
            }
            StmtKind::If(i) => self.if_stmt(i, h, line.clone()),
            StmtKind::While(wh) => {
                let it = self.first_hits(&wh.body);
                self.acc.add("loop: per iteration C(1)", it);
                *self.per_line.entry(line.clone()).or_default() += it;
                self.cond(&wh.cond, h.max(it), line.clone());
                self.body(&wh.body);
            }
            StmtKind::For(f) => {
                self.locals.insert(f.binding.name.name.clone());
                let it = self.first_hits(&f.body);
                self.acc.add("loop: per iteration C(1)", it);
                self.acc.add("declaration", h);
                *self.per_line.entry(line.clone()).or_default() += it + h;
                self.examples
                    .entry("[for loop iterations]")
                    .or_default()
                    .push((it, line.clone()));
                self.expr(&f.init, h, line.clone());
                self.cond(&f.cond, h + it, line.clone());
                self.expr(&f.incr, it, line.clone());
                self.body(&f.body);
            }
            StmtKind::ForIn(f) => {
                self.locals.insert(f.value.name.name.clone());
                if let Some(k) = &f.key {
                    self.locals.insert(k.name.name.clone());
                }
                let it = self.first_hits(&f.body);
                self.acc.add("foreach: per element C(1)", it);
                *self.per_line.entry(line.clone()).or_default() += it;
                self.expr(&f.iterable, h, line.clone());
                self.body(&f.body);
            }
            StmtKind::DoWhile(d) => {
                self.body(&d.body);
            }
            StmtKind::Block(b) => self.stmts(&b.statements),
            StmtKind::Function(f) => {
                let saved = std::mem::take(&mut self.locals);
                self.locals
                    .extend(f.params.iter().map(|p| p.name.name.clone()));
                self.begin_fn(f.name.name.clone(), &f.body);
                self.stmts(&f.body.statements);
                self.end_fn();
                self.locals = saved;
            }
            StmtKind::Class(c) => {
                let fields: HashSet<String> = c
                    .members
                    .iter()
                    .filter_map(|m| match &m.kind {
                        MemberKind::Field { name, .. } if m.static_span.is_none() => {
                            Some(name.name.clone())
                        }
                        _ => None,
                    })
                    .collect();
                for m in &c.members {
                    let fname = match &m.kind {
                        MemberKind::Method { name, .. } => format!("{}.{}", c.name.name, name.name),
                        _ => format!("{}.constructor", c.name.name),
                    };
                    if let MemberKind::Method { params, body, .. }
                    | MemberKind::Constructor { params, body } = &m.kind
                    {
                        self.fields = if m.static_span.is_none() {
                            fields.clone()
                        } else {
                            HashSet::new()
                        };
                        self.locals = params.iter().map(|p| p.name.name.clone()).collect();
                        self.begin_fn(fname, body);
                        self.stmts(&body.statements);
                        self.end_fn();
                    }
                }
                self.fields.clear();
                self.locals.clear();
            }
            _ => {}
        }
    }

    fn if_stmt(&mut self, i: &IfStmt, h: f64, line: Line) {
        self.acc.add("if: +1 per test", h);
        *self.per_line.entry(line.clone()).or_default() += h;
        self.cond(&i.cond, h, line.clone());
        self.body(&i.then_body);
        if let Some(e) = &i.else_branch {
            match &e.kind {
                ElseKind::If(i2) => {
                    let l2 = self.line(i2.cond.span.start);
                    let h2 = self.hits.get(&l2).copied().unwrap_or(h * 0.5);
                    self.if_stmt(i2, h2, l2.clone())
                }
                ElseKind::Else(b) => self.body(b),
            }
        }
    }
}

/// Assignment targets: plain names (locals reassigned) and field names written.
#[derive(Default)]
struct Assigned {
    locals: HashSet<String>,
    fields: HashSet<String>,
}

impl Assigned {
    fn target(&mut self, t: &Expr) {
        match &t.kind {
            ExprKind::Ident(n) => {
                self.locals.insert(n.clone());
            }
            ExprKind::Member { name, .. } => {
                self.fields.insert(name.name.clone());
            }
            ExprKind::Paren(x) => self.target(x),
            _ => {}
        }
    }
    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Binary {
                op, left, right, ..
            } => {
                if format!("{op:?}").ends_with("Assign") {
                    self.target(left);
                }
                self.expr(left);
                self.expr(right);
            }
            ExprKind::Unary {
                op: UnaryOp::PreInc | UnaryOp::PreDec,
                operand,
                ..
            }
            | ExprKind::Postfix {
                op: PostfixOp::Inc | PostfixOp::Dec,
                operand,
                ..
            } => {
                self.target(operand);
                self.expr(operand);
            }
            ExprKind::Unary { operand, .. } | ExprKind::Postfix { operand, .. } => {
                self.expr(operand)
            }
            ExprKind::Paren(x) | ExprKind::Cast { expr: x, .. } => self.expr(x),
            ExprKind::Member { object, .. } => self.expr(object),
            ExprKind::Index { target, index, .. } => {
                self.expr(target);
                self.expr(index);
            }
            ExprKind::Call { callee, args } => {
                self.expr(callee);
                args.iter().for_each(|a| self.expr(a));
            }
            ExprKind::Ternary {
                cond,
                then,
                otherwise,
            } => {
                self.expr(cond);
                self.expr(then);
                self.expr(otherwise);
            }
            ExprKind::Array(xs) => xs.iter().for_each(|a| self.expr(a)),
            ExprKind::Lambda(l) => {
                // A lambda body may assign anything.
                let _ = l;
            }
            _ => {}
        }
    }
    fn body(&mut self, b: &Body) {
        match b {
            Body::Block(bl) => bl.statements.iter().for_each(|s| self.stmt(s)),
            Body::Single(s) => self.stmt(s),
            Body::Empty(_) => {}
        }
    }
    fn stmt(&mut self, s: &Stmt) {
        match &s.kind {
            StmtKind::Expr(e) => self.expr(e),
            StmtKind::Var(v) => v
                .items
                .iter()
                .filter_map(|i| i.init.as_ref())
                .for_each(|e| self.expr(e)),
            StmtKind::Return(r) => r.value.iter().for_each(|e| self.expr(e)),
            StmtKind::If(i) => self.if_stmt(i),
            StmtKind::While(w) => {
                self.expr(&w.cond);
                self.body(&w.body);
            }
            StmtKind::DoWhile(d) => self.body(&d.body),
            StmtKind::For(f) => {
                self.expr(&f.init);
                self.expr(&f.cond);
                self.expr(&f.incr);
                self.body(&f.body);
            }
            StmtKind::ForIn(f) => {
                self.expr(&f.iterable);
                self.body(&f.body);
            }
            StmtKind::Block(b) => b.statements.iter().for_each(|s| self.stmt(s)),
            StmtKind::Switch(_) => {}
            _ => {}
        }
    }
    fn if_stmt(&mut self, i: &IfStmt) {
        self.expr(&i.cond);
        self.body(&i.then_body);
        if let Some(e) = &i.else_branch {
            match &e.kind {
                ElseKind::If(i2) => self.if_stmt(i2),
                ElseKind::Else(b) => self.body(b),
            }
        }
    }
}

fn crate_same(a: &Expr, b: &Expr) -> bool {
    match (&a.kind, &b.kind) {
        (ExprKind::Ident(x), ExprKind::Ident(y)) => x == y,
        (
            ExprKind::Member {
                object: o1,
                name: n1,
                ..
            },
            ExprKind::Member {
                object: o2,
                name: n2,
                ..
            },
        ) => n1.name == n2.name && crate_same(o1, o2),
        (ExprKind::This, ExprKind::This) => true,
        (
            ExprKind::Index {
                target: t1,
                index: i1,
                ..
            },
            ExprKind::Index {
                target: t2,
                index: i2,
                ..
            },
        ) => crate_same(t1, t2) && crate_same(i1, i2),
        _ => false,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let profile: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&args[1]).unwrap()).unwrap();
    let dir = Path::new(&args[2]).to_path_buf();
    let root = args.get(3).map_or("sprout.ls", |s| s.as_str());
    let mut hits: HashMap<Line, f64> = HashMap::new();
    for l in profile["lines"].as_array().unwrap() {
        let f = l["file"].as_str().unwrap().to_string();
        let line = l["line"].as_u64().unwrap() as u32;
        *hits.entry((f, line)).or_default() += l["hits"].as_f64().unwrap();
    }
    let total = profile["total_ops"].as_f64().unwrap();
    let text = std::fs::read_to_string(dir.join(root)).unwrap();
    let d2 = dir.clone();
    let mut resolver = move |from: &str, path: &str| -> Option<(String, String)> {
        let base = Path::new(from).parent().unwrap_or(Path::new(""));
        let mut parts: Vec<String> = Vec::new();
        for c in base.join(path).components() {
            match c {
                std::path::Component::ParentDir => {
                    parts.pop();
                }
                std::path::Component::Normal(x) => parts.push(x.to_string_lossy().into()),
                _ => {}
            }
        }
        let name = parts.join("/");
        std::fs::read_to_string(d2.join(&name))
            .ok()
            .map(|t| (name, t))
    };
    let parsed = parse_with_includes(root, &text, &ParseOptions::new(Version::V4), &mut resolver);
    let program = parsed.parsed.program;
    eprintln!(
        "{} diagnostics",
        parsed
            .parsed
            .diagnostics
            .iter()
            .filter(|d| d.is_error())
            .count()
    );
    let mut classes = HashSet::new();
    let mut user_fns = HashSet::new();
    for s in &program.statements {
        match &s.kind {
            StmtKind::Class(c) => {
                classes.insert(c.name.name.clone());
            }
            StmtKind::Function(fd) => {
                user_fns.insert(fd.name.name.clone());
            }
            _ => {}
        }
    }
    let mut wr = Assigned::default();
    for s in &program.statements {
        match &s.kind {
            StmtKind::Class(c) => {
                let fields: HashSet<String> = c
                    .members
                    .iter()
                    .filter_map(|m| match &m.kind {
                        MemberKind::Field { name, .. } => Some(name.name.clone()),
                        _ => None,
                    })
                    .collect();
                for m in &c.members {
                    if let MemberKind::Method { body, .. } = &m.kind {
                        let mut a = Assigned::default();
                        body.statements.iter().for_each(|s| a.stmt(s));
                        wr.fields.extend(a.fields);
                        // implicit field writes
                        wr.fields
                            .extend(a.locals.into_iter().filter(|n| fields.contains(n)));
                    }
                }
            }
            _ => wr.stmt(s),
        }
    }
    let written = wr.fields;
    let mut calls: HashMap<String, f64> = HashMap::new();
    for f in profile["functions"].as_array().unwrap() {
        let n = f["name"].as_str().unwrap();
        let n = n.split('/').next().unwrap().to_string();
        *calls.entry(n).or_default() += f["calls"].as_f64().unwrap();
    }
    let mut c = Ctx {
        written: &written,
        reassigned: HashSet::new(),
        func: String::new(),
        reads: HashMap::new(),
        paths: Vec::new(),
        in_cond: false,
        sources: &parsed.sources,
        hits: &hits,
        classes: &classes,
        user_fns: &user_fns,
        fields: HashSet::new(),
        locals: HashSet::new(),
        acc: Acc::default(),
        per_line: HashMap::new(),
        examples: HashMap::new(),
    };
    c.stmts(&program.statements);
    let est_total: f64 = c.per_line.values().sum();
    let mut cats: Vec<_> = c.acc.cats.iter().collect();
    cats.sort_by(|a, b| b.1.partial_cmp(a.1).unwrap());
    println!(
        "measured total {total:.0}; estimated (statement charges) {est_total:.0} = {:.1}% of measured",
        100.0 * est_total / total
    );
    for (k, v) in &cats {
        println!("{k:32} {v:14.0} {:6.1}%", 100.0 * *v / total);
    }
    for k in [
        "[x = x op y] (saves 1+)",
        "[for loop iterations]",
        "pow (7)",
        "arith / \\ % (5)",
        "member o.f",
        "member (implicit field)",
    ] {
        if let Some(v) = c.examples.get(k) {
            let mut agg: HashMap<String, f64> = HashMap::new();
            for (n, l) in v.iter() {
                *agg.entry(format!("{}:{}", l.0, l.1)).or_default() += n;
            }
            let mut v: Vec<_> = agg.into_iter().collect();
            v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
            println!("\n{k}: top lines");
            for (l, n) in v.iter().take(10) {
                println!("  {n:12.0}  {l}");
            }
        }
    }
    // Repeated reads of a path in one call: saving max(0, reads - 2 * calls).
    let (mut save_fin, mut save_any) = (0.0, 0.0);
    let mut top: Vec<(f64, String)> = Vec::new();
    for (f, b, fld, n, fin) in &c.paths {
        let k = calls.get(f).copied().unwrap_or(0.0);
        let sv = (n - 2.0 * k).max(0.0);
        save_any += sv;
        if *fin {
            save_fin += sv;
        }
        top.push((
            sv,
            format!("{f}: {b}.{fld} reads {n:.0} calls {k:.0} final {fin}"),
        ));
    }
    top.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
    println!(
        "\nrepeated path reads: saving if cached {save_any:.0} ({:.1}%), effectively-final fields only {save_fin:.0} ({:.1}%); {} fields written outside constructors",
        100.0 * save_any / total,
        100.0 * save_fin / total,
        written.len()
    );
    for (sv, d) in top.iter().take(25) {
        println!("  {sv:12.0}  {d}");
    }
    let mut gaps: Vec<(f64, String, String)> = Vec::new();
    for l in profile["lines"].as_array().unwrap() {
        let f = l["file"].as_str().unwrap().to_string();
        let line = l["line"].as_u64().unwrap() as u32;
        let est = c.per_line.get(&(f.clone(), line)).copied().unwrap_or(0.0);
        gaps.push((
            l["self_ops"].as_f64().unwrap() - est,
            format!("{f}:{line} est {est:.0} meas {}", l["self_ops"]),
            l["source"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(90)
                .collect(),
        ));
    }
    gaps.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
    println!("\nlargest gaps (measured - estimated)");
    for (g, l, src) in gaps.iter().take(30) {
        println!("  {g:12.0}  {l}  {src}");
    }
}
