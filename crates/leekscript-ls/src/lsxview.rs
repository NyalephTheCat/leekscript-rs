//! The LeekScript an lsx program compiles to, for the editor's generated view.
//!
//! [`generate`] compiles the program of an `.lsx` file (open documents' text first) for
//! LeekScript 4 and 5 and writes the outputs under the user cache folder
//! (`$XDG_CACHE_HOME/leekscript/lsx/…`, else `~/.cache/…`), where the editor opens them as
//! ordinary LeekScript files (with their operation lenses), plus their source maps.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::workspace::Workspace;

/// The folder holding the generated files of the program rooted at `root` (in `project`).
fn out_dir(project: &Path, root: &Path) -> Option<PathBuf> {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    // A readable, unique folder: the project's folder name, then the root's path in it.
    let rel = root.strip_prefix(project).unwrap_or(root);
    let mut dir = cache.join("leekscript").join("lsx");
    dir.push(project.file_name().unwrap_or_default());
    for c in rel.parent().into_iter().flat_map(Path::components) {
        if let std::path::Component::Normal(n) = c {
            dir.push(n);
        }
    }
    Some(dir)
}

/// The lsx prelude (`Option`, `Result`) as a file in the cache folder, written when missing
/// or stale: where go to definition leads into the prelude.
pub fn prelude_path() -> Option<PathBuf> {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    let path = cache.join("leekscript").join("lsx").join("prelude.lsx");
    let text = leekscript_lsx::adts::PRELUDE;
    if std::fs::read_to_string(&path).ok().as_deref() != Some(text) {
        std::fs::create_dir_all(path.parent()?).ok()?;
        std::fs::write(&path, text).ok()?;
    }
    Some(path)
}

/// Compiles the program containing the lsx file `path` into `out` (else the cache folder):
/// `{ outputs: [{ version, path, lines, stats }], errors: ["file:line:col: message"] }`.
pub fn generate(ws: &mut Workspace, path: &Path, out: Option<&Path>) -> Result<Value, String> {
    let project = ws.project_of(path).root;
    let root = ws
        .programs_of(path)
        .first()
        .map(|(e, _)| e.prog.root.clone())
        .unwrap_or_else(|| path.to_path_buf());
    if !crate::program::is_lsx(&root) {
        return Err(format!("{} is not an lsx program", root.display()));
    }
    let text = ws.read(&root).ok_or("file not found")?;
    let root_name = crate::program::name_of(&project, &root);
    let mut resolver = |from: &str, raw: &str| -> Option<(String, String)> {
        let name = leekscript_syntax::resolve_relative(from, raw);
        crate::graph::include_candidates(&name, from.ends_with(".lsx"))
            .into_iter()
            .find_map(|n| ws.read(&project.join(&n)).map(|t| (n, t)))
    };
    let options = leekscript_lsx::CompileOptions {
        strict: ws.settings.strict,
        ..leekscript_lsx::CompileOptions::default()
    };
    let c = leekscript_lsx::compile(&root_name, &text, &mut resolver, &options);
    let errors: Vec<String> = c.errors.iter().map(|e| c.render(e)).collect();
    let dir = match out {
        Some(d) => d.to_path_buf(),
        None => out_dir(&project, &root).ok_or("no cache folder")?,
    };
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let stem = root
        .file_stem()
        .map_or_else(|| "out".into(), |s| s.to_string_lossy().to_string());
    let mut outputs = Vec::new();
    for o in &c.outputs {
        let v = o.version.number();
        let file = dir.join(format!("{stem}.v{v}.leek"));
        std::fs::write(&file, &o.text).map_err(|e| format!("{}: {e}", file.display()))?;
        let map = dir.join(format!("{stem}.v{v}.map.json"));
        std::fs::write(&map, c.source_map_json(o))
            .map_err(|e| format!("{}: {e}", map.display()))?;
        let s = &o.stats;
        outputs.push(json!({
            "version": v,
            "path": file.to_string_lossy(),
            "lines": o.text.lines().count(),
            "stats": format!(
                "{} inlined, {} null tests, {} compound assignments, {} divisions, {} constructors, {} copies, {} cached reads, {} specialised, {} constants folded, {} shifts, {} switches, {} removed, {} singletons, {} arrays split, {} tuple returns",
                s.inlined, s.null_tests, s.compound, s.halvings, s.constructors, s.copies, s.hoisted, s.specialised, s.folded, s.shifts, s.dispatched, s.shaken, s.singletons, s.scalars, s.tuples
            ),
        }));
    }
    Ok(json!({ "outputs": outputs, "errors": errors }))
}
