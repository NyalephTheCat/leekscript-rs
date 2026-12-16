//! Workspace state: open documents, projects, include graphs and analysed programs.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

use leekscript_host::HostManifest;
use leekscript_syntax::Version;

use crate::gamedata::GameData;
use crate::graph::{IncludeGraph, Roots};
use crate::program::{Analysed, Options};
use crate::project::{ProjectConfig, load_manifest, resolve_manifest};

/// Which inlay hints are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlaySettings {
    /// Inferred types of `var` declarations and loop variables.
    pub variable_types: bool,
    /// Parameter names at call sites.
    pub parameter_names: bool,
    /// No parameter name when the argument already names it.
    pub suppress_matching: bool,
    /// Inferred return types of functions and lambdas.
    pub return_types: bool,
}

impl Default for InlaySettings {
    fn default() -> Self {
        InlaySettings {
            variable_types: true,
            parameter_names: true,
            suppress_matching: true,
            return_types: true,
        }
    }
}

impl InlaySettings {
    /// Applies `{ variableTypes: { enabled }, parameterNames: { enabled,
    /// suppressWhenArgumentMatchesName }, returnTypes: { enabled } }` (missing keys keep their
    /// value).
    pub fn apply(&mut self, v: &serde_json::Value) {
        let flag = |path: &[&str]| {
            path.iter()
                .try_fold(v, |v, k| v.get(k))
                .and_then(serde_json::Value::as_bool)
        };
        if let Some(b) = flag(&["variableTypes", "enabled"]) {
            self.variable_types = b;
        }
        if let Some(b) = flag(&["parameterNames", "enabled"]) {
            self.parameter_names = b;
        }
        if let Some(b) = flag(&["parameterNames", "suppressWhenArgumentMatchesName"]) {
            self.suppress_matching = b;
        }
        if let Some(b) = flag(&["returnTypes", "enabled"]) {
            self.return_types = b;
        }
    }
}

/// Editor settings (`initializationOptions`, `workspace/didChangeConfiguration`).
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// Explicit host manifest.
    pub manifest_path: Option<PathBuf>,
    /// Default version.
    pub version: Version,
    /// Default strict mode.
    pub strict: bool,
    /// Inlay hints.
    pub inlay: InlaySettings,
    /// The editor's own diagnostics ([`crate::lints`]).
    pub extra_diagnostics: bool,
    /// Code lenses ([`crate::lens`]).
    pub code_lens: bool,
    /// Operation costs in code lenses (estimates, or profiled when a profile is loaded).
    pub op_costs: bool,
    /// Game data file (`data/get-all`); default: [`GameData::default_path`].
    pub game_data_path: Option<PathBuf>,
    /// Flow narrowing in the analysis (diagnostics, hover, completion); off: the reference
    /// compiler's narrowing, as `lsc check`.
    pub narrowing: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            manifest_path: None,
            version: Version::V4,
            strict: false,
            inlay: InlaySettings::default(),
            extra_diagnostics: true,
            code_lens: true,
            narrowing: true,
            game_data_path: None,
            op_costs: true,
        }
    }
}

impl Settings {
    /// Applies a settings object `{ manifestPath, version, strict, inlayHints, extraDiagnostics,
    /// codeLens, narrowing, gameDataPath, opCosts }` (unknown or missing keys keep their value; a relative manifest path is
    /// resolved against `base`).
    pub fn apply(&mut self, value: &serde_json::Value, base: Option<&Path>) {
        if let Some(m) = value.get("manifestPath") {
            self.manifest_path = m.as_str().filter(|s| !s.is_empty()).map(|s| {
                let p = PathBuf::from(s);
                match base {
                    Some(b) if p.is_relative() => b.join(p),
                    _ => p,
                }
            });
        }
        if let Some(v) = value
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| Version::from_number(v as u32))
        {
            self.version = v;
        }
        if let Some(s) = value.get("strict").and_then(serde_json::Value::as_bool) {
            self.strict = s;
        }
        if let Some(x) = value
            .get("extraDiagnostics")
            .and_then(serde_json::Value::as_bool)
        {
            self.extra_diagnostics = x;
        }
        if let Some(x) = value.get("codeLens").and_then(serde_json::Value::as_bool) {
            self.code_lens = x;
        }
        if let Some(x) = value.get("narrowing").and_then(serde_json::Value::as_bool) {
            self.narrowing = x;
        }
        if let Some(x) = value.get("opCosts").and_then(serde_json::Value::as_bool) {
            self.op_costs = x;
        }
        if let Some(m) = value.get("gameDataPath") {
            self.game_data_path = m.as_str().filter(|s| !s.is_empty()).map(|s| {
                let p = PathBuf::from(s);
                match base {
                    Some(b) if p.is_relative() => b.join(p),
                    _ => p,
                }
            });
        }
        if let Some(h) = value.get("inlayHints") {
            self.inlay.apply(h);
        }
    }
}

/// The project a file belongs to.
#[derive(Debug, Clone)]
pub struct Project {
    /// Root directory (include names are relative to it).
    pub root: PathBuf,
    /// Its `leekscript.toml`, if any.
    pub config: ProjectConfig,
    /// Error reading the `leekscript.toml`.
    pub config_error: Option<String>,
}

/// An analysed program with what it was analysed with.
#[derive(Debug)]
pub struct Entry {
    /// The program.
    pub prog: Analysed,
    /// Its manifest.
    pub manifest: Option<Rc<HostManifest>>,
    /// Its project.
    pub project: Project,
}

type ManifestCache = HashMap<PathBuf, (Option<SystemTime>, Result<Rc<HostManifest>, String>)>;

/// The program of a file, for the editor (`leekscript/programInfo`).
#[derive(Debug, Clone, PartialEq)]
pub struct ProgramInfo {
    /// The project root folder.
    pub project: PathBuf,
    /// Whether the listing of the project stopped at [`crate::graph::MAX_FILES`].
    pub truncated: bool,
    /// The program roots of the file.
    pub roots: Roots,
    /// The root the user chose, if any.
    pub pinned: Option<PathBuf>,
    /// The root of the program used for hover, completion and navigation.
    pub active: Option<PathBuf>,
}

/// The server's state.
#[derive(Debug, Default)]
pub struct Workspace {
    /// Workspace folders.
    pub folders: Vec<PathBuf>,
    /// Editor settings.
    pub settings: Settings,
    /// Open documents (current text).
    pub docs: HashMap<PathBuf, String>,
    /// Analysed programs by root file.
    pub programs: HashMap<PathBuf, Entry>,
    /// Last program of each root that parsed without error (for completion while typing).
    pub last_good: HashMap<PathBuf, Entry>,
    /// The include graph of the projects.
    pub graph: IncludeGraph,
    /// The program roots of each analysed file, the primary one first.
    pub roots: HashMap<PathBuf, Roots>,
    /// The program root chosen by the user for a file (instead of the primary one).
    pub pins: HashMap<PathBuf, PathBuf>,
    manifests: ManifestCache,
    /// Operation profiles loaded by the editor (`lsc run --profile-out`), latest first.
    pub profiles: Vec<crate::cost::Profile>,
    /// lsx: what the last generated build of each program said (its Java method sizes).
    pub builds: Vec<crate::lsxview::Build>,
    /// Game data: its file, modification time and contents.
    game: Option<(PathBuf, Option<SystemTime>, Option<Rc<GameData>>)>,
    /// Messages to show to the user (manifest or configuration problems), drained by the
    /// server.
    pub messages: Vec<String>,
    reported: HashSet<String>,
}

/// Resolves an include path written in `from` (a file of the project rooted at `root`).
pub fn resolve_include(root: &Path, from: &Path, raw: &str) -> Option<PathBuf> {
    let name = leekscript_syntax::resolve_relative(&crate::program::name_of(root, from), raw);
    crate::graph::include_candidates(&name, crate::program::is_lsx(from))
        .into_iter()
        .map(|n| root.join(n))
        .find(|p| p.is_file())
}

pub use crate::graph::is_source;

impl Workspace {
    /// The current text of a file (open document, else disk).
    pub fn read(&self, path: &Path) -> Option<String> {
        if let Some(t) = self.docs.get(path) {
            return Some(t.clone());
        }
        std::fs::read_to_string(path).ok()
    }

    fn report(&mut self, msg: String) {
        if self.reported.insert(msg.clone()) {
            self.messages.push(msg);
        }
    }

    /// The project of a file: the folder of the nearest `leekscript.toml`, else its
    /// version-control root, else the workspace folder containing it, else its folder (see
    /// [`crate::graph::default_root`]).
    pub fn project_of(&self, file: &Path) -> Project {
        if let Some((root, config)) = ProjectConfig::discover_checked(file) {
            let (config, config_error) = match config {
                Ok(c) => (c, None),
                Err(e) => (ProjectConfig::default(), Some(e)),
            };
            return Project {
                root,
                config,
                config_error,
            };
        }
        let root = crate::graph::default_root(file, &self.folders);
        Project {
            root,
            config: ProjectConfig::default(),
            config_error: None,
        }
    }

    /// The game data (reloaded when its file changes; `None` when there is none). An
    /// explicit file that cannot be read is reported.
    pub fn game_data(&mut self) -> Option<Rc<GameData>> {
        let explicit = self.settings.game_data_path.clone();
        let path = explicit.clone().or_else(GameData::default_path)?;
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        let fresh = matches!(&self.game, Some((p, t, _)) if *p == path && *t == mtime);
        if !fresh {
            let loaded = if mtime.is_none() && explicit.is_none() {
                None
            } else {
                match GameData::load(&path) {
                    Ok(g) => Some(Rc::new(g)),
                    Err(e) => {
                        self.report(format!("LeekScript: cannot load the game data: {e}"));
                        None
                    }
                }
            };
            self.game = Some((path, mtime, loaded));
        }
        self.game.as_ref().and_then(|(_, _, g)| g.clone())
    }

    /// The manifest of a project (cached; reloaded when the file changes).
    pub fn manifest_for(&mut self, project: &Project) -> Option<Rc<HostManifest>> {
        let path = resolve_manifest(
            self.settings.manifest_path.as_deref(),
            Some(&project.root),
            Some(&project.config),
        )?;
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        let fresh = matches!(self.manifests.get(&path), Some((t, _)) if *t == mtime);
        if !fresh {
            let loaded = load_manifest(&path).map(Rc::new);
            self.manifests.insert(path.clone(), (mtime, loaded));
        }
        match &self.manifests[&path].1 {
            Ok(m) => Some(m.clone()),
            Err(e) => {
                let e = format!("LeekScript: cannot load the host manifest: {e}");
                self.report(e);
                None
            }
        }
    }

    /// Source files of a project directory (bounded walk, hidden and build folders skipped),
    /// with the open documents under it.
    pub fn project_files(&mut self, root: &Path) -> Vec<PathBuf> {
        self.graph.files(root, &self.docs)
    }

    /// The program roots of `file` in its project (see [`crate::graph::Roots`]).
    pub fn owners(&mut self, file: &Path) -> (Project, Roots) {
        let project = self.project_of(file);
        let roots = self.graph.roots(&project.root, file, &self.docs);
        (project, roots)
    }

    /// The analysis options of a project.
    fn options_for(&mut self, project: &Project) -> (Option<Rc<HostManifest>>, Version, bool) {
        if let Some(e) = &project.config_error {
            let e = format!("LeekScript: invalid configuration: {e}");
            self.report(e);
        }
        let manifest = self.manifest_for(project);
        let version = project
            .config
            .language_version()
            .unwrap_or(self.settings.version);
        let strict = project.config.strict.unwrap_or(self.settings.strict);
        (manifest, version, strict)
    }

    /// Parses and analyses the program rooted at `root` (open documents first, then disk).
    fn analyze_root(&mut self, project: &Project, root: &Path) {
        let (manifest, version, strict) = self.options_for(project);
        let options = Options {
            version,
            strict,
            manifest: manifest.as_deref(),
            narrowing: self.settings.narrowing,
        };
        let docs = &self.docs;
        let mut read = |p: &Path| -> Option<String> {
            docs.get(p)
                .cloned()
                .or_else(|| std::fs::read_to_string(p).ok())
        };
        let Some(prog) = Analysed::new(root, &project.root, &options, &mut read) else {
            self.programs.remove(root);
            self.last_good.remove(root);
            return;
        };
        let entry = Entry {
            prog,
            manifest: manifest.clone(),
            project: project.clone(),
        };
        if let Some(old) = self.programs.remove(root)
            && !old.prog.parse_error
        {
            self.last_good.insert(root.to_path_buf(), old);
        }
        if !entry.prog.parse_error {
            self.last_good.remove(root);
        }
        // The programs of files this one includes are stale: they are no longer roots.
        for f in entry.prog.files.iter().skip(1) {
            if f.path != root {
                self.programs.remove(&f.path);
                self.last_good.remove(&f.path);
            }
        }
        self.programs.insert(root.to_path_buf(), entry);
    }

    /// Analyses the programs containing `file` (those of its program roots); returns their
    /// roots. Programs that contained it but are no longer its roots are dropped (their root
    /// is now included by another file) or analysed again (it no longer reaches the file).
    pub fn analyze(&mut self, file: &Path) -> Vec<PathBuf> {
        let (project, found) = self.owners(file);
        let mut roots = found.roots;
        let stale: Vec<PathBuf> = self
            .programs
            .iter()
            .filter(|(r, e)| !roots.contains(r) && e.prog.file_index(file).is_some())
            .map(|(r, _)| r.clone())
            .collect();
        for r in stale {
            let (p, of_r) = self.owners(&r);
            if of_r.standalone() && p.root == project.root {
                roots.push(r);
            } else {
                self.programs.remove(&r);
                self.last_good.remove(&r);
            }
        }
        for root in &roots {
            self.analyze_root(&project, root);
        }
        roots
    }

    /// The analysed programs containing a file, with its index in each, without analysing:
    /// the program of the root the user chose for the file when there is one, else all of
    /// them, the largest first (then by root path).
    pub fn entries_of(&self, file: &Path) -> Vec<(&Entry, usize)> {
        let mut v: Vec<(&Entry, usize)> = self
            .programs
            .values()
            .filter_map(|e| e.prog.file_index(file).map(|i| (e, i)))
            .collect();
        if let Some(pin) = self.pins.get(file)
            && v.iter().any(|(e, _)| &e.prog.root == pin)
        {
            v.retain(|(e, _)| &e.prog.root == pin);
        }
        v.sort_by(|a, b| {
            b.0.prog
                .files
                .len()
                .cmp(&a.0.prog.files.len())
                .then_with(|| a.0.prog.root.cmp(&b.0.prog.root))
        });
        v
    }

    /// The analysed programs containing a file (analysing them if needed), with the file's
    /// index in each, as [`Workspace::entries_of`] orders them.
    pub fn programs_of(&mut self, file: &Path) -> Vec<(&Entry, usize)> {
        let pinned_missing = self
            .pins
            .get(file)
            .is_some_and(|p| !self.programs.contains_key(p));
        if pinned_missing
            || !self
                .programs
                .values()
                .any(|e| e.prog.file_index(file).is_some())
        {
            self.analyze(file);
        }
        self.entries_of(file)
    }

    /// What the editor shows about the program of a file: its project, its roots (the
    /// primary one first) and the root in use.
    pub fn program_info(&mut self, file: &Path) -> ProgramInfo {
        let (project, roots) = self.owners(file);
        let truncated = self.graph.truncated(&project.root);
        let active = self
            .programs_of(file)
            .first()
            .map(|(e, _)| e.prog.root.clone());
        ProgramInfo {
            project: project.root,
            truncated,
            pinned: self.pins.get(file).cloned(),
            active,
            roots,
        }
    }

    /// For completion: the program containing `file`, preferring one that parsed (the last
    /// good version when the current one has a syntax error).
    pub fn completion_program(&mut self, file: &Path) -> Option<(&Entry, usize)> {
        let roots: Vec<PathBuf> = self
            .programs_of(file)
            .iter()
            .map(|(e, _)| e.prog.root.clone())
            .collect();
        let root = roots.first()?;
        let current = &self.programs[root];
        if current.prog.parse_error
            && let Some(good) = self.last_good.get(root)
            && let Some(i) = good.prog.file_index(file)
        {
            return Some((good, i));
        }
        let i = current.prog.file_index(file)?;
        Some((current, i))
    }
}
