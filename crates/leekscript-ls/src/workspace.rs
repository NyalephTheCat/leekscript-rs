//! Workspace state: open documents, projects, include graphs and analysed programs.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

use leekscript_host::HostManifest;
use leekscript_syntax::token::{Keyword, TokenKind};
use leekscript_syntax::{Version, resolve_relative};

use crate::gamedata::GameData;
use crate::program::{Analysed, Options, name_of};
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
    /// Include lists by file: text hash and include targets.
    includes: HashMap<PathBuf, (u64, Vec<PathBuf>)>,
    manifests: ManifestCache,
    /// Operation profiles loaded by the editor (`lsc run --profile-out`), latest first.
    pub profiles: Vec<crate::cost::Profile>,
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
    [name.clone(), format!("{name}.leek"), format!("{name}.ls")]
        .into_iter()
        .map(|n| root.join(n))
        .find(|p| p.is_file())
}

/// Whether a path is a LeekScript source.
pub fn is_source(p: &Path) -> bool {
    matches!(
        p.extension().and_then(|e| e.to_str()),
        Some("ls" | "leek" | "lks")
    )
}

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

    /// The project of a file: the nearest `leekscript.toml`, else the workspace folder
    /// containing it, else its directory.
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
        let root = self
            .folders
            .iter()
            .filter(|f| file.starts_with(f))
            .max_by_key(|f| f.components().count())
            .cloned()
            .or_else(|| file.parent().map(Path::to_path_buf))
            .unwrap_or_default();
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

    /// The include targets of a file (by lexing it).
    fn includes_of(&mut self, project: &Path, file: &Path) -> Vec<PathBuf> {
        let Some(text) = self.read(file) else {
            return Vec::new();
        };
        let mut h = DefaultHasher::new();
        text.hash(&mut h);
        let hash = h.finish();
        if let Some((hh, v)) = self.includes.get(file)
            && *hh == hash
        {
            return v.clone();
        }
        let lexed = leekscript_syntax::lexer::lex(&text, Version::V4);
        let from = name_of(project, file);
        let mut out = Vec::new();
        for w in lexed.tokens.windows(3) {
            if w[0].kind == TokenKind::Keyword(Keyword::Include)
                && w[1].kind == TokenKind::LParen
                && w[2].kind == TokenKind::Str
                && w[2].text.len() >= 2
            {
                let raw = &w[2].text[1..w[2].text.len() - 1];
                let name = resolve_relative(&from, raw);
                let exact = project.join(&name);
                let found = [format!("{name}.leek"), format!("{name}.ls")]
                    .into_iter()
                    .map(|n| project.join(n))
                    .find(|p| !exact.is_file() && p.is_file());
                out.push(found.unwrap_or(exact));
            }
        }
        self.includes
            .insert(file.to_path_buf(), (hash, out.clone()));
        out
    }

    /// Source files of a project directory (bounded walk, hidden and build folders skipped).
    pub fn project_files(&self, root: &Path) -> Vec<PathBuf> {
        let mut out = BTreeSet::new();
        let mut stack = vec![(root.to_path_buf(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in rd.flatten() {
                let p = e.path();
                let name = e.file_name();
                let name = name.to_string_lossy();
                if name.starts_with('.') || name == "node_modules" || name == "target" {
                    continue;
                }
                match e.file_type() {
                    Ok(t) if t.is_dir() && depth < 12 => stack.push((p, depth + 1)),
                    Ok(t) if t.is_file() && is_source(&p) => {
                        out.insert(p);
                    }
                    _ => {}
                }
                if out.len() > 5000 {
                    return out.into_iter().collect();
                }
            }
        }
        for d in self.docs.keys() {
            if d.starts_with(root) && is_source(d) {
                out.insert(d.clone());
            }
        }
        out.into_iter().collect()
    }

    /// The root files whose program contains `file`: the files of its project that no other
    /// file includes and that reach it through includes (itself when none does).
    pub fn owners(&mut self, file: &Path) -> (Project, Vec<PathBuf>) {
        let project = self.project_of(file);
        let mut files = self.project_files(&project.root);
        if !files.iter().any(|f| f == file) {
            files.push(file.to_path_buf());
        }
        let mut graph: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
        let mut included = HashSet::new();
        for f in &files {
            let inc = self.includes_of(&project.root, f);
            for i in &inc {
                if i != f {
                    included.insert(i.clone());
                }
            }
            graph.insert(f.clone(), inc);
        }
        let mut owners = Vec::new();
        for f in files.iter().filter(|f| !included.contains(*f)) {
            let mut seen = HashSet::new();
            let mut stack = vec![f.clone()];
            while let Some(x) = stack.pop() {
                if !seen.insert(x.clone()) {
                    continue;
                }
                if let Some(next) = graph.get(&x) {
                    stack.extend(next.iter().cloned());
                }
            }
            if seen.contains(file) {
                owners.push(f.clone());
            }
        }
        if owners.is_empty() {
            owners.push(file.to_path_buf());
        }
        (project, owners)
    }

    /// Analyses the programs containing `file`; returns their roots.
    pub fn analyze(&mut self, file: &Path) -> Vec<PathBuf> {
        let (project, roots) = self.owners(file);
        if let Some(e) = &project.config_error {
            let e = format!("LeekScript: invalid configuration: {e}");
            self.report(e);
        }
        let manifest = self.manifest_for(&project);
        let options = Options {
            version: project
                .config
                .language_version()
                .unwrap_or(self.settings.version),
            strict: project.config.strict.unwrap_or(self.settings.strict),
            manifest: manifest.as_deref(),
            narrowing: self.settings.narrowing,
        };
        for root in &roots {
            let docs = &self.docs;
            let mut read = |p: &Path| -> Option<String> {
                docs.get(p)
                    .cloned()
                    .or_else(|| std::fs::read_to_string(p).ok())
            };
            let Some(prog) = Analysed::new(root, &project.root, &options, &mut read) else {
                self.programs.remove(root);
                continue;
            };
            let entry = Entry {
                prog,
                manifest: manifest.clone(),
                project: project.clone(),
            };
            if let Some(old) = self.programs.remove(root)
                && !old.prog.parse_error
            {
                self.last_good.insert(root.clone(), old);
            }
            if !entry.prog.parse_error {
                self.last_good.remove(root);
            }
            self.programs.insert(root.clone(), entry);
        }
        roots
    }

    /// The analysed programs containing a file (analysing them if needed), with the file's
    /// index in each.
    pub fn programs_of(&mut self, file: &Path) -> Vec<(&Entry, usize)> {
        if !self
            .programs
            .values()
            .any(|e| e.prog.file_index(file).is_some())
        {
            self.analyze(file);
        }
        let mut v: Vec<(&Entry, usize)> = self
            .programs
            .values()
            .filter_map(|e| e.prog.file_index(file).map(|i| (e, i)))
            .collect();
        v.sort_by(|a, b| a.0.prog.root.cmp(&b.0.prog.root));
        v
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
