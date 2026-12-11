//! Operation costs: static estimates of what a function costs per call, and profiles
//! measured by `lsc run --profile-out` (shown as code lenses; the VS Code extension also
//! shows the per-line costs).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use leekscript_host::HostManifest;
use leekscript_runtime::stdlib::FUNCTIONS;
use leekscript_syntax::ast::{
    BinaryOp, Block, Body, ElseKind, Expr, ExprKind, MemberKind, Stmt, StmtKind,
};
use serde_json::Value;

use crate::index::Sym;
use crate::program::Analysed;
use crate::walk::{Node, walk, walk_expr};

/// A static estimate: operations run once, and per iteration of the loops (unknown counts).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Estimate {
    /// Operations outside loops.
    pub fixed: i64,
    /// Operations of one iteration of each loop, summed.
    pub per_iteration: i64,
}

impl Estimate {
    fn add(self, o: Estimate) -> Estimate {
        Estimate {
            fixed: self.fixed + o.fixed,
            per_iteration: self.per_iteration + o.per_iteration,
        }
    }

    fn max(self, o: Estimate) -> Estimate {
        Estimate {
            fixed: self.fixed.max(o.fixed),
            per_iteration: self.per_iteration.max(o.per_iteration),
        }
    }

    /// Everything as run once per iteration.
    fn in_loop(self) -> Estimate {
        Estimate {
            fixed: 0,
            per_iteration: self.fixed + self.per_iteration,
        }
    }

    /// The lens text (`≈ 12 ops per call`, `≈ 3 ops + 40 per loop iteration`).
    pub fn label(&self) -> String {
        if self.per_iteration > 0 {
            format!(
                "≈ {} ops + {} per loop iteration",
                thousands(self.fixed),
                thousands(self.per_iteration)
            )
        } else {
            format!("≈ {} ops per call", thousands(self.fixed))
        }
    }
}

/// `1234567` as `1,234,567`.
pub fn thousands(n: i64) -> String {
    let s = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// Fixed cost of a binary operator (as the interpreter charges it).
fn op_cost(op: BinaryOp) -> i64 {
    use BinaryOp::*;
    match op {
        Mul | MulAssign => 2,
        Div | DivAssign | IntDiv | IntDivAssign | Mod | ModAssign => 5,
        Pow | PowAssign => 7,
        And | Or | Elvis => 0,
        _ => 1,
    }
}

/// Estimates the operations of a program's functions.
pub struct Estimator<'a> {
    p: &'a Analysed,
    manifest: Option<&'a HostManifest>,
    functions: HashMap<&'a str, &'a Block>,
    memo: HashMap<String, i64>,
    stack: Vec<String>,
}

impl<'a> Estimator<'a> {
    /// An estimator of a program (host function costs from the manifest).
    pub fn new(p: &'a Analysed, manifest: Option<&'a HostManifest>) -> Self {
        let mut functions = HashMap::new();
        for s in &p.ast.statements {
            if let StmtKind::Function(f) = &s.kind {
                functions.entry(f.name.name.as_str()).or_insert(&f.body);
            }
        }
        Estimator {
            p,
            manifest,
            functions,
            memo: HashMap::new(),
            stack: Vec::new(),
        }
    }

    /// The bodies of the functions and methods, by the offset of their name.
    pub fn bodies(&self) -> HashMap<u32, &'a Block> {
        let mut out = HashMap::new();
        walk(&self.p.ast.statements, &mut |n, enter| {
            if enter {
                match n {
                    Node::Stmt(s) => {
                        if let StmtKind::Function(f) = &s.kind {
                            out.insert(f.name.span.start, &f.body);
                        }
                    }
                    Node::Member(m) => {
                        if let MemberKind::Method { name, body, .. } = &m.kind {
                            out.insert(name.span.start, body);
                        }
                    }
                    _ => {}
                }
            }
            true
        });
        out
    }

    /// The estimate of a body.
    pub fn block(&mut self, b: &Block) -> Estimate {
        self.stmts(&b.statements)
    }

    fn stmts(&mut self, ss: &[Stmt]) -> Estimate {
        ss.iter()
            .fold(Estimate::default(), |a, s| a.add(self.stmt(s)))
    }

    fn body(&mut self, b: &Body) -> Estimate {
        match b {
            Body::Block(b) => self.stmts(&b.statements),
            Body::Single(s) => self.stmt(s),
            Body::Empty(_) => Estimate::default(),
        }
    }

    fn once(&mut self, e: &Expr) -> Estimate {
        Estimate {
            fixed: self.expr(e),
            per_iteration: 0,
        }
    }

    fn stmt(&mut self, s: &Stmt) -> Estimate {
        match &s.kind {
            StmtKind::Expr(e) => self.once(e),
            StmtKind::Var(v) => {
                v.items
                    .iter()
                    .filter_map(|i| i.init.as_ref())
                    .fold(Estimate::default(), |a, e| {
                        let x = self.once(e);
                        a.add(x).add(Estimate {
                            fixed: 1,
                            per_iteration: 0,
                        })
                    })
            }
            StmtKind::Global(g) => {
                g.items
                    .iter()
                    .filter_map(|i| i.init.as_ref())
                    .fold(Estimate::default(), |a, e| {
                        let x = self.once(e);
                        a.add(x)
                    })
            }
            StmtKind::Return(r) => r
                .value
                .as_ref()
                .map_or(Estimate::default(), |e| self.once(e)),
            StmtKind::If(i) => self.if_stmt(i),
            StmtKind::While(w) => {
                let c = self.once(&w.cond);
                c.add(self.body(&w.body)).in_loop()
            }
            StmtKind::DoWhile(d) => {
                let c = self.once(&d.cond);
                c.add(self.body(&d.body)).in_loop()
            }
            StmtKind::For(f) => {
                let init = self.once(&f.init);
                let c = self.once(&f.cond);
                let i = self.once(&f.incr);
                init.add(c.add(i).add(self.body(&f.body)).in_loop())
            }
            StmtKind::ForIn(f) => {
                let it = self.once(&f.iterable);
                it.add(
                    self.body(&f.body)
                        .add(Estimate {
                            fixed: 1,
                            per_iteration: 0,
                        })
                        .in_loop(),
                )
            }
            StmtKind::ForIt(f) => {
                let it = self.once(&f.iterable);
                it.add(self.body(&f.body).in_loop())
            }
            StmtKind::Switch(sw) => {
                let subject = self.once(&sw.subject);
                let mut worst = Estimate::default();
                for c in &sw.clauses {
                    let x = self.stmts(&c.body);
                    worst = worst.max(x);
                }
                subject.add(worst)
            }
            StmtKind::Block(b) => self.stmts(&b.statements),
            _ => Estimate::default(),
        }
    }

    fn if_stmt(&mut self, i: &leekscript_syntax::ast::IfStmt) -> Estimate {
        let c = self.once(&i.cond);
        let t = self.body(&i.then_body);
        let e = match &i.else_branch {
            Some(e) => match &e.kind {
                ElseKind::If(inner) => self.if_stmt(inner),
                ElseKind::Else(b) => self.body(b),
            },
            None => Estimate::default(),
        };
        c.add(t.max(e))
    }

    /// The operations of an expression (functions and lambdas it creates not run).
    fn expr(&mut self, e: &Expr) -> i64 {
        let mut calls: Vec<&Expr> = Vec::new();
        let mut total = 0;
        walk_expr(e, &mut |n, enter| {
            let Node::Expr(x) = n else { return true };
            if !enter {
                return true;
            }
            match &x.kind {
                ExprKind::Function(_) | ExprKind::Lambda(_) => return false,
                ExprKind::Binary { op, .. } => total += op_cost(*op),
                ExprKind::Unary { .. }
                | ExprKind::Postfix { .. }
                | ExprKind::Index { .. }
                | ExprKind::Slice { .. }
                | ExprKind::Member { .. }
                | ExprKind::Array(_)
                | ExprKind::Map(_)
                | ExprKind::Set(_)
                | ExprKind::Object(_) => total += 1,
                ExprKind::Call { .. } => calls.push(x),
                _ => {}
            }
            true
        });
        for c in calls {
            total += self.call(c);
        }
        total
    }

    /// The operations of a call (the callee's own when known).
    fn call(&mut self, c: &Expr) -> i64 {
        let ExprKind::Call { callee, .. } = &c.kind else {
            return 0;
        };
        let ExprKind::Ident(name) = &callee.kind else {
            return 1;
        };
        match self
            .p
            .index
            .occ_at(callee.span.start as usize)
            .map(|o| &o.sym)
        {
            Some(Sym::System(_)) => self
                .manifest
                .and_then(|m| m.functions.iter().find(|f| &f.name == name))
                .map(|f| f.cost)
                .or_else(|| FUNCTIONS.iter().find(|d| d.name == name).map(|d| d.cost))
                .unwrap_or(1),
            Some(Sym::Function(_)) => 1 + self.function(name),
            _ => 1,
        }
    }

    /// The fixed operations of a user function (0 when recursive).
    fn function(&mut self, name: &str) -> i64 {
        if let Some(&c) = self.memo.get(name) {
            return c;
        }
        if self.stack.iter().any(|s| s == name) {
            return 0;
        }
        let Some(&body) = self.functions.get(name) else {
            return 0;
        };
        self.stack.push(name.to_string());
        let c = self.block(body).fixed;
        self.stack.pop();
        self.memo.insert(name.to_string(), c);
        c
    }
}

/// A function's measured operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measured {
    /// Qualified name (`f`, `f/2`, `Class.method`).
    pub name: String,
    /// Its file.
    pub file: Option<PathBuf>,
    /// Calls.
    pub calls: u64,
    /// Operations, calls included.
    pub inclusive: i64,
}

/// A profile written by `lsc run --profile-out`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Profile {
    /// Project root (file names are relative to it).
    pub root: PathBuf,
    /// Total operations.
    pub total: i64,
    /// Functions.
    pub functions: Vec<Measured>,
}

impl Profile {
    /// Reads a profile file.
    pub fn load(path: &Path, root: Option<&Path>) -> Result<Profile, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let v: Value =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        Profile::parse(&v, root)
    }

    /// Reads a profile: `lsc run --profile-out` (`root`, `total`, `files`, functions with
    /// `file` indexes and `inclusive`), or a `lab profile --out` report (`total_ops`,
    /// functions with `file` names and `inclusive_ops`). `root`: the project root, when the
    /// profile does not say.
    pub fn parse(v: &Value, root: Option<&Path>) -> Result<Profile, String> {
        let root = v["root"]
            .as_str()
            .map(PathBuf::from)
            .or_else(|| root.map(Path::to_path_buf))
            .ok_or("profile without a root")?;
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        let files: Vec<PathBuf> = v["files"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|f| root.join(f))
                    .collect()
            })
            .unwrap_or_default();
        let functions = v["functions"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|f| Measured {
                        name: f["name"].as_str().unwrap_or_default().to_string(),
                        file: match &f["file"] {
                            Value::Number(n) => {
                                n.as_u64().and_then(|i| files.get(i as usize).cloned())
                            }
                            Value::String(s) if !s.is_empty() => Some(root.join(s)),
                            _ => None,
                        },
                        calls: f["calls"].as_u64().unwrap_or(0),
                        inclusive: f["inclusive"]
                            .as_i64()
                            .or_else(|| f["inclusive_ops"].as_i64())
                            .unwrap_or(0),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Profile {
            root,
            total: v["total"]
                .as_i64()
                .or_else(|| v["total_ops"].as_i64())
                .unwrap_or(0),
            functions,
        })
    }

    /// The measure of a function (`name`, or one of its overloads `name/n`) of a file.
    pub fn function(&self, name: &str, file: &Path) -> Option<Measured> {
        let found: Vec<&Measured> = self
            .functions
            .iter()
            .filter(|f| {
                (f.name == name
                    || f.name
                        .strip_prefix(name)
                        .is_some_and(|r| r.starts_with('/')))
                    && f.file.as_deref().is_none_or(|p| p == file)
            })
            .collect();
        if found.is_empty() {
            return None;
        }
        Some(Measured {
            name: name.to_string(),
            file: Some(file.to_path_buf()),
            calls: found.iter().map(|f| f.calls).sum(),
            inclusive: found.iter().map(|f| f.inclusive).sum(),
        })
    }

    /// The lens text of a measure.
    pub fn label(&self, m: &Measured) -> String {
        let share = 100.0 * m.inclusive as f64 / self.total.max(1) as f64;
        let per_call = if m.calls > 0 {
            format!(" · {} per call", thousands(m.inclusive / m.calls as i64))
        } else {
            String::new()
        };
        format!(
            "profiled: {} ops ({share:.1}%) in {} call{}{per_call}",
            thousands(m.inclusive),
            thousands(m.calls as i64),
            if m.calls == 1 { "" } else { "s" }
        )
    }
}
