//! lsx modules in the editor: the names a file sees (its own and the ones it imports), what
//! the project's other modules export, and the edits that import a name.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use leekscript_syntax::{Version, resolve_relative};
use lsp_types::{SymbolKind, TextEdit};

use crate::graph::Outline;
use crate::lines::LineMap;
use crate::workspace::Workspace;

/// A name another module exports.
#[derive(Debug, Clone, PartialEq)]
pub struct Exported {
    /// The name.
    pub name: String,
    /// What it is (a variable for a re-export).
    pub kind: SymbolKind,
    /// The module's file.
    pub file: PathBuf,
    /// The module's path written in the importing file (`../gen/cell`).
    pub path: String,
}

/// The modules seen from an lsx file.
#[derive(Debug, Clone)]
pub struct Modules {
    /// The file's own outline (declarations, imports).
    pub outline: Rc<Outline>,
    /// The file's name in its project (`/`-separated), what its imports are relative to.
    pub name: String,
    /// What the project's other lsx files export.
    pub exported: Vec<Exported>,
}

impl Modules {
    /// The modules seen from `file` (an lsx file).
    pub fn of(ws: &mut Workspace, file: &Path) -> Modules {
        let root = ws.project_of(file).root;
        let outline = ws.graph.outline(file, &ws.docs, Version::V5);
        let mut exported = Vec::new();
        for f in ws.project_files(&root) {
            if f == file || !crate::program::is_lsx(&f) {
                continue;
            }
            let o = ws.graph.outline(&f, &ws.docs, Version::V5);
            let path = module_path(&root, file, &f);
            for name in &o.exports {
                let kind = o
                    .symbols
                    .iter()
                    .find(|s| s.container.is_none() && &s.name == name)
                    .map_or(SymbolKind::VARIABLE, |s| s.kind);
                exported.push(Exported {
                    name: name.clone(),
                    kind,
                    file: f.clone(),
                    path: path.clone(),
                });
            }
        }
        exported.sort_by(|a, b| (&a.name, &a.path).cmp(&(&b.name, &b.path)));
        Modules {
            outline,
            name: crate::program::name_of(&root, file),
            exported,
        }
    }

    /// The top-level names the file sees: its declarations and its imports' local names.
    pub fn visible(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .outline
            .symbols
            .iter()
            .filter(|s| s.container.is_none())
            .map(|s| s.name.clone())
            .collect();
        for i in &self.outline.imports {
            out.extend(
                i.names
                    .iter()
                    .map(|(n, alias, _)| alias.clone().unwrap_or_else(|| n.clone())),
            );
            out.extend(i.namespace.clone());
        }
        out.sort();
        out.dedup();
        out
    }

    /// The edit removing the import of `name` (the local name) from the file (`text`): the
    /// entry, or the statement when it is the only one.
    pub fn unimport_edit(&self, text: &str, name: &str) -> Option<TextEdit> {
        let lines = LineMap::new(text);
        let (i, k) = self.outline.imports.iter().find_map(|i| {
            i.names
                .iter()
                .position(|(n, alias, _)| alias.as_deref().unwrap_or(n) == name)
                .map(|k| (i, k))
        })?;
        let (start, end) = if i.names.len() == 1 {
            // The statement and its line break.
            let end = text[i.end..]
                .find('\n')
                .map_or(text.len(), |n| i.end + n + 1);
            (text[..i.start].rfind('\n').map_or(0, |n| n + 1), end)
        } else if k + 1 < i.names.len() {
            (i.names[k].2.start, i.names[k + 1].2.start)
        } else {
            (i.names[k - 1].2.end, i.names[k].2.end)
        };
        Some(TextEdit {
            range: lines.range(text, start, end),
            new_text: String::new(),
        })
    }

    /// The edit importing `name` from the module written `path` into the file (`text`): the
    /// name added to an import of that module, else a new `import` after the last one (or
    /// before the first statement).
    pub fn import_edit(&self, text: &str, path: &str, name: &str) -> TextEdit {
        let lines = LineMap::new(text);
        let target = resolve_relative(&self.name, path);
        let insert = |at: usize, new_text: String| {
            let p = lines.position(text, at);
            TextEdit {
                range: lsp_types::Range::new(p, p),
                new_text,
            }
        };
        if let Some(i) = self.outline.imports.iter().find(|i| {
            i.namespace.is_none()
                && !i.names.is_empty()
                && resolve_relative(&self.name, &i.path) == target
        }) {
            let end = i.names.last().map_or(i.end, |n| n.2.end);
            return insert(end, format!(", {name}"));
        }
        let line = format!("import {{ {name} }} from \"{path}\"\n");
        match self.outline.imports.iter().map(|i| i.end).max() {
            Some(end) => match text[end..].find('\n') {
                Some(nl) => insert(end + nl + 1, line),
                None => insert(text.len(), format!("\n{}", line.trim_end())),
            },
            None => {
                let at = self
                    .outline
                    .first_statement
                    .map_or(text.len(), |s| text[..s].rfind('\n').map_or(0, |i| i + 1));
                insert(at, format!("{line}\n"))
            }
        }
    }
}

/// The module path of `target` written in `from`: relative to its folder, without the
/// `.lsx` extension.
pub fn module_path(root: &Path, from: &Path, target: &Path) -> String {
    let p = crate::actions::include_path(root, from, target);
    p.strip_suffix(".lsx").map(str::to_string).unwrap_or(p)
}
