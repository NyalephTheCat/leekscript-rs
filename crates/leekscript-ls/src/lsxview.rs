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

/// What the last generated build of a program said about its sources: its Java methods near
/// the JVM's limit (Leek Wars refuses the AI beyond it), shown as warnings while the files are
/// as they were built.
#[derive(Debug, Clone)]
pub struct Build {
    /// The program's root.
    pub root: PathBuf,
    /// The warnings: file, its text when built, range in it, message.
    pub warnings: Vec<BuildWarning>,
}

/// A warning of a build, in an lsx source.
#[derive(Debug, Clone)]
pub struct BuildWarning {
    /// The file.
    pub path: PathBuf,
    /// Its text when built (the warning is shown while the file is unchanged).
    pub text: String,
    /// Byte range in it.
    pub start: usize,
    /// End of the range.
    pub end: usize,
    /// The message.
    pub message: String,
}

/// The diagnostic code of [`BuildWarning`]s.
pub const JAVA_METHOD_SIZE: &str = "JAVA_METHOD_SIZE";

/// The Java methods of `c`'s outputs near the limit, as warnings in its sources (each method
/// once, with its largest size among the versions).
fn size_warnings(c: &leekscript_lsx::Compiled, project: &Path, root: &Path) -> Vec<BuildWarning> {
    let mut out: Vec<BuildWarning> = Vec::new();
    let mut seen: Vec<(String, u32)> = Vec::new();
    let mut methods: Vec<&leekscript_lsx::size::Method> =
        c.outputs.iter().flat_map(|o| &o.methods).collect();
    methods.sort_by_key(|m| std::cmp::Reverse(m.bytes));
    let files = c.sources.files();
    for m in methods {
        if m.bytes < leekscript_lsx::size::WARN || seen.contains(&(m.name.clone(), m.span.start)) {
            continue;
        }
        seen.push((m.name.clone(), m.span.start));
        // The main block (and the fields' initialisers): the root's first line.
        let (file, start) = if m.span.is_empty() {
            (0, 0)
        } else {
            let file = c.sources.locate(m.span.start as usize).file;
            (file, m.span.start as usize - files[file].start)
        };
        let text = c.sources.file_text(file).to_string();
        // Its span (its name), at most to the end of the line.
        let line_end = text[start..].find('\n').map_or(text.len(), |i| start + i);
        let end = (start + m.span.len()).min(line_end);
        let end = if end == start { line_end } else { end };
        let path = if file == 0 {
            root.to_path_buf()
        } else {
            project.join(&files[file].name)
        };
        out.push(BuildWarning {
            path,
            text,
            start,
            end,
            message: format!(
                "`{}` makes a Java method of about {} bytes, {}% of the JVM's 65 535 limit \
                 (beyond it Leek Wars refuses the AI: CODE_TOO_LARGE); split it (last build)",
                m.name,
                m.bytes,
                m.bytes * 100 / leekscript_lsx::size::LIMIT
            ),
        });
    }
    out
}

/// Compiles the program containing the lsx file `path` into `out` (else the cache folder):
/// `{ outputs: [{ version, path, lines, stats, methods }], errors: ["file:line:col: message"] }`
/// (`methods`: the five largest Java methods, `{ name, bytes }`). Its warnings about Java
/// method sizes are kept in `ws.builds` for the diagnostics.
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
    ws.builds.retain(|b| b.root != root);
    ws.builds.push(Build {
        root: root.clone(),
        warnings: size_warnings(&c, &project, &root),
    });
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
        let methods: Vec<Value> = o
            .methods
            .iter()
            .take(5)
            .map(|m| json!({ "name": m.name, "bytes": m.bytes }))
            .collect();
        outputs.push(json!({
            "version": v,
            "path": file.to_string_lossy(),
            "lines": o.text.lines().count(),
            "methods": methods,
            "stats": format!(
                "{} inlined, {} null tests, {} compound assignments, {} divisions, {} constructors, {} copies, {} cached reads, {} specialised, {} constants folded, {} shifts, {} switches, {} removed, {} singletons, {} arrays split, {} tuple returns",
                s.inlined, s.null_tests, s.compound, s.halvings, s.constructors, s.copies, s.hoisted, s.specialised, s.folded, s.shifts, s.dispatched, s.shaken, s.singletons, s.scalars, s.tuples
            ),
        }));
    }
    Ok(json!({ "outputs": outputs, "errors": errors }))
}
