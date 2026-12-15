//! Profiling builds (`--profile`): operations per function, and per statement in the
//! functions marked `@profile`, reported with `debug` at the end of each turn.
//!
//! Applied last, to the optimised tree, so the counts are those of the code that runs. Each
//! function, method and constructor counts its calls, its inclusive operations and its
//! exclusive ones (without the functions it calls); the main code is `main`. Counts are
//! deterministic, so the instrumentation's own cost is measured at the start of each turn
//! (an instrumented and a plain empty function) and taken out exactly: what is reported is the
//! cost of the uninstrumented program, up to one operation per `return value`.
//!
//! Report lines: `prof <tab> name <tab> calls <tab> inclusive <tab> exclusive`, and for the
//! statements of `@profile` functions `prof-line <tab> function <tab> file:line <tab> count
//! <tab> operations`. A statement left by `return`, `break` or `continue` is not counted.

use std::collections::HashSet;

use leekscript_syntax::ast::*;
use leekscript_syntax::{ParseOptions, SourceMap, Version, parse};

use crate::visit::*;

/// Parses `text` as statements of `version` (internal snippets).
fn stmts(text: &str, version: Version) -> Vec<Stmt> {
    let p = parse(text, &ParseOptions::new(version));
    debug_assert!(
        p.diagnostics.iter().all(|d| !d.is_error()),
        "profile snippet: {text}: {:?}",
        p.diagnostics
    );
    p.program.statements
}

fn entry(version: Version) -> Vec<Stmt> {
    stmts(
        "var __lsxPt = getOperations(), __lsxPc = __lsxPC, __lsxPo = __lsxPO, __lsxPr, __lsxPd, __lsxPl, __lsxPn\n__lsxPC = 0",
        version,
    )
}

fn exit(id: usize, version: Version) -> Vec<Stmt> {
    stmts(
        &format!(
            "__lsxPd = getOperations() - __lsxPt - __lsxPJ - (__lsxPO - __lsxPo) * __lsxPW\n\
             __lsxPI[{id}] += __lsxPd\n\
             __lsxPE[{id}] += __lsxPd - __lsxPC\n\
             __lsxPN[{id}]++\n\
             __lsxPC = __lsxPc + __lsxPd + __lsxPJ + __lsxPK"
        ),
        version,
    )
}

/// `return e` → `__lsxPr = e; <exit>; return __lsxPr` (and `return` → `<exit>; return`).
struct Returns {
    exit: Vec<Stmt>,
    version: Version,
}

impl Returns {
    fn replace(&self, s: Stmt) -> Vec<Stmt> {
        let StmtKind::Return(r) = &s.kind else {
            return vec![s];
        };
        if r.optional {
            return vec![s];
        }
        let mut out = Vec::new();
        let mut ret = s.clone();
        if let Some(v) = &r.value {
            let mut set = stmts("__lsxPr = 0", self.version);
            if let StmtKind::Expr(Expr {
                kind: ExprKind::Binary { right, .. },
                ..
            }) = &mut set[0].kind
            {
                **right = v.clone();
            }
            out.extend(set);
            ret = stmts("return __lsxPr", self.version).remove(0);
        }
        out.extend(self.exit.clone());
        out.push(ret);
        out
    }

    fn list(&mut self, list: &mut Vec<Stmt>) {
        let mut out = Vec::with_capacity(list.len());
        for mut s in std::mem::take(list) {
            if matches!(s.kind, StmtKind::Return(_)) {
                out.extend(self.replace(s));
            } else {
                self.visit_stmt(&mut s);
                out.push(s);
            }
        }
        *list = out;
    }
}

impl VisitMut for Returns {
    fn visit_expr(&mut self, _e: &mut Expr) {}

    fn visit_block(&mut self, b: &mut Block) {
        self.list(&mut b.statements);
    }

    fn visit_body(&mut self, b: &mut Body) {
        if let Body::Single(s) = b {
            let span = s.span;
            let mut list = vec![(**s).clone()];
            self.list(&mut list);
            *b = Body::Block(Block {
                statements: list,
                span,
            });
            return;
        }
        walk_body(self, b);
    }

    fn visit_stmt(&mut self, s: &mut Stmt) {
        match &mut s.kind {
            StmtKind::Function(_) | StmtKind::Class(_) => {}
            StmtKind::Switch(sw) => {
                for c in &mut sw.clauses {
                    self.list(&mut c.body);
                }
            }
            _ => walk_stmt(self, s),
        }
    }
}

/// Instruments one body (function `id`); `lines`: count its statements, from line id `first`.
fn body(
    statements: &mut Vec<Stmt>,
    id: usize,
    version: Version,
    lines: Option<&mut Vec<(String, String)>>,
    name: &str,
    sources: &SourceMap,
) {
    if let Some(lines) = lines {
        let mut out = Vec::new();
        for s in std::mem::take(statements) {
            let skip = matches!(
                s.kind,
                StmtKind::Return(_) | StmtKind::Function(_) | StmtKind::Class(_)
            );
            if skip {
                out.push(s);
                continue;
            }
            let at = sources.locate(s.span.start as usize);
            let file = sources
                .files()
                .get(at.file)
                .map_or("?".to_string(), |f| f.name.clone());
            let k = lines.len();
            lines.push((name.to_string(), format!("{file}:{}", at.pos.line)));
            out.extend(stmts("__lsxPl = getOperations()", version));
            out.push(s);
            out.extend(stmts(
                &format!(
                    "__lsxPL[{k}] += getOperations() - __lsxPl - __lsxPQ\n__lsxPM[{k}]++\n__lsxPO++"
                ),
                version,
            ));
        }
        *statements = out;
    }
    let mut r = Returns {
        exit: exit(id, version),
        version,
    };
    r.list(statements);
    let ends = matches!(
        statements.last().map(|s| &s.kind),
        Some(StmtKind::Return(_))
    );
    if !ends {
        statements.extend(exit(id, version));
    }
    let mut all = entry(version);
    all.append(statements);
    *statements = all;
}

fn string_lit(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Instruments `program` (an output of `version`). `profiled`: the functions (`f`,
/// `Class.m`) whose statements are counted.
pub fn instrument(
    program: &mut Program,
    version: Version,
    sources: &SourceMap,
    profiled: &HashSet<String>,
) {
    // 0: main, 1: the calibration function.
    let mut names: Vec<String> = vec![
        "main".into(),
        "(calibration)".into(),
        "(calibration)".into(),
        "(calibration)".into(),
    ];
    // Slot 0: the calibration's statement.
    let mut lines: Vec<(String, String)> = vec![(String::new(), String::new())];
    for s in &mut program.statements {
        match &mut s.kind {
            StmtKind::Function(f) => {
                let id = names.len();
                names.push(f.name.name.clone());
                let l = profiled.contains(&f.name.name).then_some(&mut lines);
                body(
                    &mut f.body.statements,
                    id,
                    version,
                    l,
                    &f.name.name,
                    sources,
                );
            }
            StmtKind::Class(c) => {
                let class = c.name.name.clone();
                for m in &mut c.members {
                    let (label, b) = match &mut m.kind {
                        MemberKind::Method { name, body, .. } => {
                            (format!("{class}.{}", name.name), body)
                        }
                        MemberKind::Constructor { body, .. } => (format!("new {class}"), body),
                        MemberKind::Field { .. } => continue,
                    };
                    let id = names.len();
                    let l = profiled.contains(&label).then_some(&mut lines);
                    body(&mut b.statements, id, version, l, &label, sources);
                    names.push(label);
                }
            }
            _ => {}
        }
    }
    // Main: the top-level statements other than declarations.
    let (decls, mut main): (Vec<Stmt>, Vec<Stmt>) = std::mem::take(&mut program.statements)
        .into_iter()
        .partition(|s| matches!(s.kind, StmtKind::Function(_) | StmtKind::Class(_)));
    let report = "__lsxPReport()";
    let mut r = Returns {
        exit: [exit(0, version), stmts(report, version)].concat(),
        version,
    };
    r.list(&mut main);
    let ends = matches!(main.last().map(|s| &s.kind), Some(StmtKind::Return(_)));
    if !ends {
        main.extend(exit(0, version));
        main.extend(stmts(report, version));
    }
    let n = names.len();
    let m = lines.len();
    let fill = |a: &str, k: usize| match version {
        Version::V4 | Version::V1 | Version::V2 | Version::V3 => format!("fill({a}, 0, {k})"),
        _ => format!("{a}.fill(0, {k})"),
    };
    let quoted = |xs: Vec<String>| xs.join(", ");
    let support = format!(
        "global __lsxPI = [], __lsxPE = [], __lsxPN = [], __lsxPL = [], __lsxPM = [], __lsxPC = 0, __lsxPJ = 0, __lsxPK = 0, __lsxPQ = 0, __lsxPO = 0, __lsxPW = 0\n\
         global __lsxPNames = [{names}]\n\
         global __lsxPLines = [{lines}]\n\
         function __lsxPCalI() {{ }}\n\
         function __lsxPCalS() {{ __lsxPn = 0 }}\n\
         function __lsxPCalL() {{ __lsxPn = 0 }}\n\
         function __lsxPCalP() {{ }}\n\
         function __lsxPReport() {{\n\
         \tfor (var i = 0; i < {n}; i++) {{ if (__lsxPN[i] > 0 && (i == 0 || i > 3)) debug(\"prof\\t\" + __lsxPNames[i] + \"\\t\" + __lsxPN[i] + \"\\t\" + __lsxPI[i] + \"\\t\" + __lsxPE[i]) }}\n\
         \tfor (var k = 0; k < {nl}; k++) {{ if (__lsxPM[k] > 0 && k > 0) debug(\"prof-line\\t\" + __lsxPLines[k] + \"\\t\" + __lsxPM[k] + \"\\t\" + __lsxPL[k]) }}\n\
         }}\n",
        names = quoted(names.iter().map(|s| string_lit(s)).collect()),
        lines = quoted(
            lines
                .iter()
                .map(|(f, l)| string_lit(&format!("{f}\t{l}")))
                .collect()
        ),
        nl = lines.len(),
    );
    let mut support = stmts(&support, version);
    // The calibration functions: empty (1), one statement (2), the same statement counted
    // (3, line slot 0).
    for s in &mut support {
        if let StmtKind::Function(f) = &mut s.kind {
            match f.name.name.as_str() {
                "__lsxPCalI" => body(&mut f.body.statements, 1, version, None, "", sources),
                "__lsxPCalS" => body(&mut f.body.statements, 2, version, None, "", sources),
                "__lsxPCalL" => {
                    // A list of its own: its statement counts in slot 0.
                    let mut slot = Vec::new();
                    body(
                        &mut f.body.statements,
                        3,
                        version,
                        Some(&mut slot),
                        "",
                        sources,
                    );
                }
                _ => {}
            }
        }
    }
    // Each turn: reset, calibrate, then main's window opens.
    let start = format!(
        "__lsxPI = []\n{}\n__lsxPE = []\n{}\n__lsxPN = []\n{}\n__lsxPL = []\n{}\n__lsxPM = []\n{}\n\
         __lsxPC = 0\n__lsxPJ = 0\n__lsxPK = 0\n__lsxPQ = 0\n__lsxPO = 0\n__lsxPW = 0\n\
         var __lsxC1 = getOperations()\n__lsxPCalP()\n__lsxC1 = getOperations() - __lsxC1\n\
         var __lsxC2 = getOperations()\n__lsxPCalI()\n__lsxC2 = getOperations() - __lsxC2\n\
         __lsxPJ = __lsxPI[1]\n__lsxPK = __lsxC2 - __lsxC1 - __lsxPJ\n\
         var __lsxPl = getOperations()\n__lsxPL[0] += getOperations() - __lsxPl\n__lsxPQ = __lsxPL[0]\n__lsxPL[0] = 0\n\
         __lsxPCalS()\n__lsxPCalL()\n__lsxPW = __lsxPI[3] - __lsxPI[2]\n\
         __lsxPI[1] = 0\n__lsxPI[2] = 0\n__lsxPI[3] = 0\n__lsxPL[0] = 0\n__lsxPM[0] = 0\n__lsxPO = 0\n__lsxPC = 0",
        fill("__lsxPI", n),
        fill("__lsxPE", n),
        fill("__lsxPN", n),
        fill("__lsxPL", m),
        fill("__lsxPM", m),
    );
    let mut start = stmts(&start, version);
    let mut main_entry = entry(version);
    // `__lsxPl` is declared by the calibration above.
    if let StmtKind::Var(d) = &mut main_entry[0].kind {
        d.items.retain(|i| i.name.name != "__lsxPl");
    }
    start.extend(main_entry);
    start.extend(main);
    let mut out = support;
    out.extend(decls);
    out.extend(start);
    program.statements = out;
}
