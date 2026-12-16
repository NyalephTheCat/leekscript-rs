//! Code lenses: above each function, class, method, field and global, its number of
//! references; on methods, what they override and how many subclasses override them; on
//! classes, their subclasses. Each lens runs `leekscript.showReferences` (uri, position,
//! locations), which the VS Code extension maps to the references view.

use std::collections::BTreeMap;
use std::path::Path;

use leekscript_analysis::Analysis;
use lsp_types::{CodeLens, Command, Location, Range};
use serde_json::json;

use crate::index::Sym;
use crate::program::Analysed;
use crate::uri::path_to_uri;
use crate::workspace::Workspace;

/// The command the lenses run.
pub const SHOW_REFERENCES: &str = "leekscript.showReferences";

#[derive(Default)]
struct Item {
    range: Range,
    refs: Vec<Location>,
    overrides: Option<(String, Location)>,
    overridden: Vec<Location>,
    subclasses: Vec<Location>,
    countable: bool,
    /// Operation costs: measured (profile), else estimated.
    cost: Option<String>,
}

fn location(p: &Analysed, span: leekscript_syntax::Span) -> Location {
    let (file, range) = p.span_range(span);
    Location::new(path_to_uri(&p.files[file].path), range)
}

fn add(v: &mut Vec<Location>, l: Location) {
    if !v.contains(&l) {
        v.push(l);
    }
}

fn is_method(a: &Analysis, c: usize, name: &str) -> bool {
    a.classes[c].methods.iter().any(|m| m.name == name)
}

/// `textDocument/codeLens`.
pub fn code_lenses(ws: &mut Workspace, path: &Path) -> Vec<CodeLens> {
    if !ws.settings.code_lens {
        return Vec::new();
    }
    let mut items: BTreeMap<usize, Item> = BTreeMap::new();
    let costs = ws.settings.op_costs;
    let profiles = ws.profiles.clone();
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let profile = profiles.iter().find(|pr| canonical.starts_with(&pr.root));
    // lsx: the last build's estimates of this file's functions, while it is unchanged.
    let built: Vec<crate::lsxview::BuildCost> = ws
        .builds
        .iter()
        .flat_map(|b| &b.costs)
        .filter(|b| b.path == path)
        .cloned()
        .collect();
    for (e, fi) in ws.programs_of(path) {
        let p = &e.prog;
        let a = &p.analysis;
        let mut estimator = crate::cost::Estimator::new(p, e.manifest.as_deref());
        let bodies = estimator.bodies();
        for o in p.index.occs.iter().filter(|o| o.decl) {
            let (file, start) = p.locate(o.span.start as usize);
            if file != fi {
                continue;
            }
            // Main-block variables count too (function 0 is the main block).
            let countable = match o.sym {
                Sym::Function(_) | Sym::Class(_) | Sym::Member(..) | Sym::Global(_) => true,
                Sym::Local(v) => {
                    a.vars[v].func == 0
                        && a.vars[v].kind == leekscript_analysis::VarKind::Local
                        && p.ast.statements.iter().any(|st| {
                            matches!(st.kind, leekscript_syntax::ast::StmtKind::Var(_))
                                && st.span.start <= o.span.start
                                && o.span.end <= st.span.end
                        })
                }
                _ => false,
            };
            if !countable {
                continue;
            }
            if let Sym::Member(_, n) = &o.sym
                && n == "constructor"
            {
                continue;
            }
            let item = items.entry(start).or_default();
            item.range = p.span_range(o.span).1;
            item.countable = true;
            // Operation costs of functions and methods.
            let qualified = match &o.sym {
                Sym::Function(n) => Some(n.clone()),
                Sym::Member(c, n) if is_method(a, *c, n) => {
                    Some(format!("{}.{n}", a.classes[*c].name))
                }
                _ => None,
            };
            if costs
                && item.cost.is_none()
                && let Some(q) = qualified
            {
                let at = item.range.start.line;
                let text = &p.files[fi].text;
                item.cost = profile
                    .and_then(|pr| pr.function(&q, &canonical).map(|m| pr.label(&m)))
                    .or_else(|| {
                        built
                            .iter()
                            .find(|b| b.line == at && &b.text == text)
                            .map(|b| b.label.clone())
                    })
                    .or_else(|| {
                        bodies
                            .get(&o.span.start)
                            .map(|b| estimator.block(b))
                            .filter(|x| x.fixed > 0 || x.per_iteration > 0)
                            .map(|x| x.label())
                    });
            }
            for r in p.index.refs(&o.sym).filter(|r| !r.decl) {
                add(&mut item.refs, location(p, r.span));
            }
            match &o.sym {
                Sym::Member(c, n) if is_method(a, *c, n) => {
                    let chain = a.class_chain(*c);
                    if let Some(&k) = chain.iter().skip(1).find(|&&k| is_method(a, k, n))
                        && let Some(d) = p.index.decls(&Sym::Member(k, n.clone())).next()
                    {
                        item.overrides =
                            Some((format!("{}.{n}", a.classes[k].name), location(p, d.span)));
                    }
                    for k in (0..a.classes.len())
                        .filter(|&k| k != *c && a.class_chain(k).contains(c) && is_method(a, k, n))
                    {
                        for d in p.index.decls(&Sym::Member(k, n.clone())) {
                            add(&mut item.overridden, location(p, d.span));
                        }
                    }
                }
                Sym::Class(c) => {
                    for k in
                        (0..a.classes.len()).filter(|&k| k != *c && a.classes[k].parent == Some(*c))
                    {
                        for d in p.index.decls(&Sym::Class(k)) {
                            add(&mut item.subclasses, location(p, d.span));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let uri = path_to_uri(path);
    let lens = |range: Range, title: String, locs: &[Location]| CodeLens {
        range,
        command: Some(Command {
            title,
            command: SHOW_REFERENCES.into(),
            arguments: Some(vec![json!(uri), json!(range.start), json!(locs)]),
        }),
        data: None,
    };
    let mut out = Vec::new();
    for item in items.values().filter(|i| i.countable) {
        let n = item.refs.len();
        let plural =
            |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        out.push(lens(
            item.range,
            plural(n, "reference", "references"),
            &item.refs,
        ));
        if let Some((name, l)) = &item.overrides {
            out.push(lens(
                item.range,
                format!("overrides {name}"),
                std::slice::from_ref(l),
            ));
        }
        if !item.overridden.is_empty() {
            out.push(lens(
                item.range,
                format!("overridden by {}", item.overridden.len()),
                &item.overridden,
            ));
        }
        if let Some(c) = &item.cost {
            out.push(CodeLens {
                range: item.range,
                command: Some(Command {
                    title: c.clone(),
                    command: String::new(),
                    arguments: None,
                }),
                data: None,
            });
        }
        if !item.subclasses.is_empty() {
            out.push(lens(
                item.range,
                plural(item.subclasses.len(), "subclass", "subclasses"),
                &item.subclasses,
            ));
        }
    }
    out
}
