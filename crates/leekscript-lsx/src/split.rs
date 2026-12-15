//! Split output (v4): the optimised program as one file per source module, the main file
//! including the others (`include("perceive/reach.v4.leek")`), for reading the output next to
//! the sources.
//!
//! The bundle runs its statements in order ([`crate::modules`]: a module's at its first
//! import). `include` is textual (spec §7.9): the included file's statements run where the
//! `include` stands. So each module's statements go to its file, and the main file includes
//! it where its first statement stood. Functions are declared before anything runs, so they
//! may move freely; globals, classes and top-level code keep their order: a module whose
//! order-sensitive statements are interleaved with another file's keeps those in the main file
//! (its functions still go to its file). Statements the compiler made (the build-time tables'
//! classes, …) and the files that are not modules of the program (the prelude) stay in the
//! main file.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use leekscript_syntax::ast::*;
use leekscript_syntax::{Program, SourceMap, Span};

/// One module's file.
pub struct Part {
    /// Its path relative to the main file's folder (`perceive/reach.v4.leek`).
    pub path: String,
    /// Its statements, in order.
    pub program: Program,
}

/// The main program (with its `include`s) and the modules' files.
pub fn split(tree: &Program, sources: &SourceMap, version: u32) -> (Program, Vec<Part>) {
    let files = sources.files();
    let root_dir = Path::new(&files[0].name)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    // A module's output path, or `None` for files that stay in the main file.
    let path_of = |f: usize| -> Option<String> {
        if f == 0 {
            return None;
        }
        let name = &files[f].name;
        let p = Path::new(name);
        if !matches!(
            p.extension().and_then(|e| e.to_str()),
            Some("lsx" | "leek" | "ls")
        ) {
            return None;
        }
        let rel = p.strip_prefix(&root_dir).unwrap_or(p);
        let mut out = PathBuf::new();
        for c in rel.components() {
            match c {
                Component::Normal(x) => out.push(x),
                Component::ParentDir => out.push("up"),
                _ => {}
            }
        }
        out.set_extension("");
        let s = out.to_string_lossy().replace('\\', "/");
        Some(format!("{s}.v{version}.leek"))
    };
    let file_of = |s: &Stmt| sources.file_at(s.span.start as usize);
    let ordered = |s: &Stmt| !matches!(s.kind, StmtKind::Function(_));
    let stmts = &tree.statements;
    // (the build-time tables' classes, `Lsx`, `Lsx2`, …: the main file's)
    let tables = |s: &Stmt| {
        matches!(&s.kind, StmtKind::Class(c)
            if c.name.name.strip_prefix(crate::comptime::CLASS)
                .is_some_and(|r| r.chars().all(|c| c.is_ascii_digit())))
    };
    let owner: Vec<Option<usize>> = stmts
        .iter()
        .map(|s| {
            let f = file_of(s);
            path_of(f).filter(|_| !tables(s)).map(|_| f)
        })
        .collect();
    // Modules whose order-sensitive statements form one run among the order-sensitive ones.
    let mut contiguous: HashMap<usize, bool> = HashMap::new();
    let mut last: Option<Option<usize>> = None;
    let mut closed: Vec<usize> = Vec::new();
    for (s, o) in stmts.iter().zip(&owner) {
        if !ordered(s) {
            continue;
        }
        if last != Some(*o) {
            if let Some(Some(prev)) = last {
                closed.push(prev);
            }
            if let Some(f) = o
                && closed.contains(f)
            {
                contiguous.insert(*f, false);
            }
            last = Some(*o);
        }
        if let Some(f) = o {
            contiguous.entry(*f).or_insert(true);
        }
    }
    // Where each moved module is included: at its first order-sensitive statement (else at
    // its first statement).
    let mut anchor: HashMap<usize, usize> = HashMap::new();
    for (k, (s, o)) in stmts.iter().zip(&owner).enumerate() {
        let Some(f) = *o else { continue };
        let moves_ordered = contiguous.get(&f).copied().unwrap_or(true);
        if ordered(s) && moves_ordered {
            anchor
                .entry(f)
                .and_modify(|a| {
                    if !ordered(&stmts[*a]) {
                        *a = k
                    }
                })
                .or_insert(k);
        } else {
            anchor.entry(f).or_insert(k);
        }
    }
    let mut parts: Vec<(usize, Vec<Stmt>)> = Vec::new();
    let mut main = Vec::new();

    let part = |parts: &mut Vec<(usize, Vec<Stmt>)>, f: usize| -> usize {
        match parts.iter().position(|(g, _)| *g == f) {
            Some(i) => i,
            None => {
                parts.push((f, Vec::new()));
                parts.len() - 1
            }
        }
    };
    for (k, (s, o)) in stmts.iter().zip(&owner).enumerate() {
        if let Some(f) = anchor.iter().find(|(_, a)| **a == k).map(|(f, _)| *f) {
            main.push(include(&path_of(f).unwrap_or_default()));
        }
        let Some(f) = *o else {
            main.push(s.clone());
            continue;
        };
        let moves = !ordered(s) || contiguous.get(&f).copied().unwrap_or(true);
        if !moves {
            main.push(s.clone());
            continue;
        }
        let i = part(&mut parts, f);
        parts[i].1.push(s.clone());
    }
    let program = |statements| Program {
        statements,
        ..tree.clone()
    };
    let parts = parts
        .into_iter()
        .map(|(f, s)| Part {
            path: path_of(f).unwrap_or_default(),
            program: program(s),
        })
        .collect();
    (program(main), parts)
}

fn include(path: &str) -> Stmt {
    let span = Span::default();
    Stmt {
        kind: StmtKind::Include(IncludeStmt {
            path: StringLit {
                raw: format!("\"{path}\""),
                value: path.to_string(),
            },
            path_span: span,
        }),
        span,
    }
}
