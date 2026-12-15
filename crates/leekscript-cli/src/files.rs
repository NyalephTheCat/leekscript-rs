//! Files on disk: projects (`leekscript.toml`), program names and `include` resolution.

use std::path::{Path, PathBuf};

use leekscript_host::HostManifest;
use leekscript_ls::project::{self, ProjectConfig};
use leekscript_syntax::{Version, resolve_relative};

/// Extensions of LeekScript files.
pub const EXTENSIONS: [&str; 2] = ["leek", "ls"];

/// The project of a file: root folder (where `leekscript.toml` is, else the version-control
/// root, else the current folder when it holds the file, else the file's folder),
/// configuration and host manifest.
pub struct Project {
    /// Root folder: program and include names are relative to it.
    pub root: PathBuf,
    /// The configuration (empty without `leekscript.toml`).
    pub config: ProjectConfig,
    /// The host manifest, if any.
    pub manifest: Option<HostManifest>,
}

impl Project {
    /// The project of `path` (a file or a folder); `manifest` overrides the configured one.
    pub fn open(path: &Path, manifest: Option<&Path>) -> Result<Project, String> {
        let path = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let (root, config) = match ProjectConfig::discover_checked(&path) {
            Some((root, config)) => (root, config?),
            // As the language server: the version-control root, else the current folder
            // (the workspace) when it holds the path, else the path's folder.
            None => {
                let home = std::env::var_os("HOME").map(PathBuf::from);
                let cwd: Vec<PathBuf> = std::env::current_dir()
                    .and_then(std::fs::canonicalize)
                    .into_iter()
                    .filter(|d| d.parent().is_some() && Some(d) != home.as_ref())
                    .collect();
                (
                    leekscript_ls::graph::default_root(&path, &cwd),
                    ProjectConfig::default(),
                )
            }
        };
        let manifest = project::resolve_manifest(manifest, Some(&root), Some(&config))
            .map(|p| project::load_manifest(&p))
            .transpose()?;
        Ok(Project {
            root,
            config,
            manifest,
        })
    }

    /// The language version: the flag, else the configuration, else 4.
    pub fn version(&self, flag: Option<u32>) -> Version {
        flag.or(self.config.version)
            .and_then(Version::from_number)
            .unwrap_or(Version::V4)
    }

    /// The program name of a file: its path relative to the root, with `/` separators.
    pub fn name_of(&self, file: &Path) -> Result<String, String> {
        let abs = std::fs::canonicalize(file).map_err(|e| format!("{}: {e}", file.display()))?;
        let rel = abs.strip_prefix(&self.root).unwrap_or(&abs);
        Ok(rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"))
    }

    /// The path to show for a program name.
    pub fn display_path(&self, name: &str) -> String {
        let full = self.root.join(name);
        match std::env::current_dir() {
            Ok(cwd) => full
                .strip_prefix(&cwd)
                .map_or_else(|_| full.display().to_string(), |p| p.display().to_string()),
            Err(_) => full.display().to_string(),
        }
    }

    /// Resolves `include(path)` written in the file named `from`: the name relative to the
    /// root, as written, else with a `.leek` or `.ls` extension.
    pub fn resolve(&self, from: &str, path: &str) -> Option<(String, String)> {
        let name = resolve_relative(from, path);
        // `.lsx` first from an lsx file, last otherwise (as the language server does).
        let candidates = leekscript_ls::graph::include_candidates(&name, from.ends_with(".lsx"));
        candidates.into_iter().find_map(|n| {
            let file = self.root.join(&n);
            if !file.is_file() {
                return None;
            }
            std::fs::read_to_string(file).ok().map(|text| (n, text))
        })
    }
}

/// The project's files read at run time (`fileRead` with a computed path): relative to the
/// calling file, like literal paths, under the project root.
pub struct ProjectFiles(pub PathBuf);

impl leekscript_runtime::FileSource for ProjectFiles {
    fn resolve(&self, from: &str, path: &str) -> String {
        resolve_relative(from, path)
    }

    fn read(&self, name: &str) -> Option<String> {
        let file = self.0.join(name);
        file.is_file()
            .then(|| std::fs::read_to_string(file).ok())
            .flatten()
    }
}

/// The LeekScript files of `path`: itself if it is a file, else the `.leek` / `.ls` files
/// under it (recursively, hidden folders skipped), sorted.
pub fn source_files(path: &Path) -> Result<Vec<PathBuf>, String> {
    if !path.is_dir() {
        if !path.exists() {
            return Err(format!("{}: no such file or directory", path.display()));
        }
        return Ok(vec![path.to_path_buf()]);
    }
    let mut out = Vec::new();
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for entry in entries.flatten() {
            let p = entry.path();
            let hidden = p
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'));
            if p.is_dir() {
                if !hidden {
                    stack.push(p);
                }
            } else if p
                .extension()
                .is_some_and(|x| EXTENSIONS.iter().any(|e| x == *e))
            {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}
