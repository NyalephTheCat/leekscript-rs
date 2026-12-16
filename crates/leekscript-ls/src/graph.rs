//! The include graph of a project: its source files, what each one includes, and the program
//! roots reaching a file.
//!
//! Leek Wars runs one file per leek (the *program root*); the files it includes, directly or
//! through other includes, are part of its program and see every class, function and global
//! the program declares. A file opened on its own is therefore analysed through the
//! program(s) of the root(s) that include it: the files of its project that nothing includes
//! and that reach it. A file nothing includes is its own root.
//!
//! The graph caches the listing of each project (walked again after [`LISTING_TTL`] or when
//! told that files were created or deleted) and the includes and top-level declarations of
//! each file (computed again when the file changes: its modification time and size on disk,
//! or the text of the open document), so that finding the roots of a file costs no reading
//! once the project is known. The command line and the language server share it, so that
//! `lsc check <file>` and the editor agree on the program a file belongs to.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use leekscript_syntax::ast::{ExportDecl, ImportKind, MemberKind, Stmt, StmtKind};
use leekscript_syntax::token::{Keyword, TokenKind};
use leekscript_syntax::{ParseOptions, Version, resolve_relative};

use crate::program::name_of;

/// Most source files listed in one project.
pub const MAX_FILES: usize = 20_000;
/// Most directory entries visited while listing one project.
const MAX_ENTRIES: usize = 200_000;
/// Deepest folder visited below a project root.
const MAX_DEPTH: usize = 16;
/// How long the listing of a project is trusted before it is walked again (files created or
/// deleted outside the editor; the editor's file events refresh it at once).
pub const LISTING_TTL: Duration = Duration::from_secs(5);

/// Whether a path is a LeekScript source (`.ls`, `.leek`, `.lks`) or an lsx one (`.lsx`).
pub fn is_source(p: &Path) -> bool {
    matches!(
        p.extension().and_then(|e| e.to_str()),
        Some("ls" | "leek" | "lks" | "lsx")
    )
}

/// Folders never listed: hidden ones, dependencies and build outputs.
fn skipped_dir(name: &str) -> bool {
    name.starts_with('.') || name == "node_modules" || name == "target"
}

/// The version-control root of `start` (a file or a folder): the nearest folder holding a
/// `.git` (a folder, or a file for worktrees and submodules), the home folder and the
/// filesystem root aside (a dotfiles repository is not a project).
pub fn vcs_root(start: &Path) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut dir = if start.is_dir() {
        Some(start)
    } else {
        start.parent()
    };
    while let Some(d) = dir {
        if d.join(".git").exists() {
            let top = d.parent().is_none() || home.as_deref() == Some(d);
            return (!top).then(|| d.to_path_buf());
        }
        dir = d.parent();
    }
    None
}

/// The root folder of the project of `file` when it has no `leekscript.toml`: its
/// version-control root, else the deepest of `folders` (the editor's workspace folders)
/// containing it, else its own folder.
pub fn default_root(file: &Path, folders: &[PathBuf]) -> PathBuf {
    if let Some(v) = vcs_root(file) {
        return v;
    }
    folders
        .iter()
        .filter(|f| file.starts_with(f))
        .max_by_key(|f| f.components().count())
        .cloned()
        .or_else(|| {
            if file.is_dir() {
                Some(file.to_path_buf())
            } else {
                file.parent().map(Path::to_path_buf)
            }
        })
        .unwrap_or_default()
}

/// What a file's cached facts were computed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stamp {
    /// A file on disk: its modification time and size.
    Disk(Option<SystemTime>, u64),
    /// An open document: a hash of its text.
    Text(u64),
}

fn text_stamp(text: &str) -> Stamp {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    Stamp::Text(h.finish())
}

fn disk_stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    Some(Stamp::Disk(m.modified().ok(), m.len()))
}

/// A top-level declaration of a file (for workspace symbols and missing includes).
#[derive(Debug, Clone, PartialEq)]
pub struct TopSymbol {
    /// Its name.
    pub name: String,
    /// What it is.
    pub kind: lsp_types::SymbolKind,
    /// The range of its name.
    pub range: lsp_types::Range,
    /// The class of a member.
    pub container: Option<String>,
}

/// lsx: an `import` statement of a file (offsets in the file).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Import {
    /// The module path, as written.
    pub path: String,
    /// The statement's range.
    pub start: usize,
    /// End of the statement.
    pub end: usize,
    /// `{ a, b as c }`: (name, alias, range of the entry).
    pub names: Vec<(String, Option<String>, std::ops::Range<usize>)>,
    /// `* as Ns`.
    pub namespace: Option<String>,
}

/// The declarations of a file parsed on its own.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outline {
    /// Classes it declares.
    pub classes: Vec<String>,
    /// Functions it declares.
    pub functions: Vec<String>,
    /// Globals it declares.
    pub globals: Vec<String>,
    /// Every top-level declaration and class member.
    pub symbols: Vec<TopSymbol>,
    /// lsx: the names it exports (re-exports included).
    pub exports: Vec<String>,
    /// lsx: its imports.
    pub imports: Vec<Import>,
    /// Start of its first statement that is not an `import` (where a new one goes before),
    /// when it has one.
    pub first_statement: Option<usize>,
}

impl Outline {
    /// Whether the file declares `name` at top level (class, function or global).
    pub fn declares(&self, name: &str) -> bool {
        self.classes.iter().any(|c| c == name)
            || self.functions.iter().any(|f| f == name)
            || self.globals.iter().any(|g| g == name)
    }

    /// The outline of `text` (an lsx source when `lsx`).
    pub fn of(text: &str, version: Version, lsx: bool) -> Outline {
        let options = if lsx {
            ParseOptions {
                lsx: true,
                ..ParseOptions::new(Version::V5)
            }
        } else {
            ParseOptions::new(version)
        };
        let parsed = leekscript_syntax::parse(text, &options);
        let lines = crate::lines::LineMap::new(text);
        let h = &parsed.program.hoisted;
        let mut out = Outline {
            // Lexically (`class Name`), as the formatter finds them: a file that does not
            // parse still declares its classes.
            classes: leekscript_fmt::declared_classes(text, version),
            functions: h.functions.iter().map(|f| f.name.name.clone()).collect(),
            globals: h.globals.iter().map(|g| g.name.clone()).collect(),
            symbols: Vec::new(),
            exports: Vec::new(),
            imports: Vec::new(),
            first_statement: None,
        };
        let mut push =
            |name: &str, kind, span: leekscript_syntax::Span, container: Option<&str>| {
                if !name.is_empty() {
                    out.symbols.push(TopSymbol {
                        name: name.to_string(),
                        kind,
                        range: lines.range(text, span.start as usize, span.end as usize),
                        container: container.map(str::to_string),
                    });
                }
            };
        use lsp_types::SymbolKind as K;
        for s in &parsed.program.statements {
            match &s.kind {
                StmtKind::Import(i) => {
                    let (names, namespace) = match &i.kind {
                        ImportKind::Named(n) => (
                            n.iter()
                                .map(|(n, a)| {
                                    let end = a.as_ref().unwrap_or(n).span.end as usize;
                                    let range = n.span.start as usize..end;
                                    (n.name.clone(), a.as_ref().map(|a| a.name.clone()), range)
                                })
                                .collect(),
                            None,
                        ),
                        ImportKind::Namespace(ns) => (Vec::new(), Some(ns.name.clone())),
                    };
                    out.imports.push(Import {
                        path: i.path.value.clone(),
                        start: s.span.start as usize,
                        end: s.span.end as usize,
                        names,
                        namespace,
                    });
                    continue;
                }
                StmtKind::Export(ExportDecl::Decl(d)) => {
                    out.exports.extend(declared_names(d));
                }
                StmtKind::Export(ExportDecl::From { names, .. }) => {
                    out.exports.extend(names.iter().map(|n| n.name.clone()));
                }
                _ => {}
            }
            if out.first_statement.is_none() {
                out.first_statement = Some(s.span.start as usize);
            }
            let s = match &s.kind {
                StmtKind::Export(ExportDecl::Decl(d)) => &**d,
                _ => s,
            };
            match &s.kind {
                StmtKind::Function(f) => push(&f.name.name, K::FUNCTION, f.name.span, None),
                StmtKind::Class(c) => {
                    push(&c.name.name, K::CLASS, c.name.span, None);
                    for m in &c.members {
                        match &m.kind {
                            MemberKind::Field { name, .. } => {
                                push(&name.name, K::FIELD, name.span, Some(&c.name.name))
                            }
                            MemberKind::Method { name, .. } => {
                                push(&name.name, K::METHOD, name.span, Some(&c.name.name))
                            }
                            MemberKind::Constructor { .. } => {}
                        }
                    }
                }
                StmtKind::Global(g) => {
                    for i in &g.items {
                        push(&i.name.name, K::VARIABLE, i.name.span, None);
                    }
                }
                StmtKind::Var(v) => {
                    for i in &v.items {
                        push(&i.name.name, K::VARIABLE, i.name.span, None);
                    }
                }
                _ => {}
            }
        }
        out
    }
}

/// The names a top-level declaration declares (a payload enum's variants too).
fn declared_names(s: &Stmt) -> Vec<String> {
    match &s.kind {
        StmtKind::Function(f) => vec![f.name.name.clone()],
        StmtKind::Class(c) => {
            let mut v = vec![c.name.name.clone()];
            if let Some(k) = &c.enum_constants
                && k.iter().any(|k| k.fields.is_some())
            {
                v.extend(k.iter().map(|k| k.name.name.clone()));
            }
            v
        }
        StmtKind::Global(g) => g.items.iter().map(|i| i.name.name.clone()).collect(),
        StmtKind::Var(v) => v.items.iter().map(|i| i.name.name.clone()).collect(),
        _ => Vec::new(),
    }
}

/// What is known of one file.
#[derive(Debug)]
struct Facts {
    stamp: Stamp,
    /// The project root its includes were resolved in, and the include targets.
    includes: Option<(PathBuf, Vec<PathBuf>)>,
    /// Its declarations, by version.
    outline: Option<(Version, Rc<Outline>)>,
}

/// The source files of a project.
#[derive(Debug)]
struct Listing {
    files: Vec<(PathBuf, Option<Stamp>)>,
    walked: Instant,
    stale: bool,
    truncated: bool,
}

/// The program roots of a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Roots {
    /// The roots, the one with the most files first (then by path): the files of the project
    /// that nothing includes and that reach the file (itself when it is not included).
    pub roots: Vec<PathBuf>,
    /// The number of files of each root's program, in the same order.
    pub sizes: Vec<usize>,
    /// The files that include it directly.
    pub includers: Vec<PathBuf>,
}

impl Roots {
    /// Whether the file is its own program (nothing includes it).
    pub fn standalone(&self) -> bool {
        self.includers.is_empty()
    }
}

/// The include graph of the projects seen so far (see the module documentation).
#[derive(Debug, Default)]
pub struct IncludeGraph {
    listings: HashMap<PathBuf, Listing>,
    facts: HashMap<PathBuf, Facts>,
}

impl IncludeGraph {
    /// Forgets what is known of `path` (it changed on disk) and, when `created_or_deleted`,
    /// the listings (they are walked again on next use).
    pub fn changed(&mut self, path: &Path, created_or_deleted: bool) {
        self.facts.remove(path);
        if created_or_deleted {
            for l in self.listings.values_mut() {
                l.stale = true;
            }
        }
    }

    /// Forgets everything.
    pub fn clear(&mut self) {
        self.listings.clear();
        self.facts.clear();
    }

    /// Whether the last listing of `root` stopped at [`MAX_FILES`].
    pub fn truncated(&self, root: &Path) -> bool {
        self.listings.get(root).is_some_and(|l| l.truncated)
    }

    fn listing(&mut self, root: &Path) -> &Listing {
        let fresh = self
            .listings
            .get(root)
            .is_some_and(|l| !l.stale && l.walked.elapsed() < LISTING_TTL);
        if !fresh {
            let (files, truncated) = walk(root);
            // Files whose size or time changed since the last listing lose their facts.
            for (p, stamp) in &files {
                if let Some(f) = self.facts.get(p)
                    && matches!(f.stamp, Stamp::Disk(..))
                    && Some(f.stamp) != *stamp
                {
                    self.facts.remove(p);
                }
            }
            self.listings.insert(
                root.to_path_buf(),
                Listing {
                    files,
                    walked: Instant::now(),
                    stale: false,
                    truncated,
                },
            );
        }
        &self.listings[root]
    }

    /// The source files of the project rooted at `root` (sorted), with the open documents
    /// under it.
    pub fn files(&mut self, root: &Path, open: &HashMap<PathBuf, String>) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self
            .listing(root)
            .files
            .iter()
            .map(|(p, _)| p.clone())
            .collect();
        let mut extra: Vec<PathBuf> = open
            .keys()
            .filter(|d| d.starts_with(root) && is_source(d))
            .filter(|d| out.binary_search(d).is_err())
            .cloned()
            .collect();
        if !extra.is_empty() {
            out.append(&mut extra);
            out.sort();
        }
        out
    }

    /// The stamp of a file now, and its text when it had to be read.
    fn current_stamp(&self, file: &Path, open: &HashMap<PathBuf, String>) -> Option<Stamp> {
        if let Some(t) = open.get(file) {
            return Some(text_stamp(t));
        }
        // Between listings, a listed file is trusted to be as listed.
        for l in self.listings.values() {
            if let Ok(i) = l.files.binary_search_by(|(p, _)| p.as_path().cmp(file)) {
                return l.files[i].1;
            }
        }
        disk_stamp(file)
    }

    fn facts(&mut self, file: &Path, open: &HashMap<PathBuf, String>) -> Option<&mut Facts> {
        let stamp = self.current_stamp(file, open)?;
        let keep = self.facts.get(file).is_some_and(|f| f.stamp == stamp);
        if !keep {
            self.facts.insert(
                file.to_path_buf(),
                Facts {
                    stamp,
                    includes: None,
                    outline: None,
                },
            );
        }
        self.facts.get_mut(file)
    }

    /// The files `file` includes (resolved in the project rooted at `root`: relative to the
    /// file's folder, a leading `/` from the root; as written, else with a `.leek` or `.ls`
    /// extension). A missing target is kept as written.
    pub fn includes(
        &mut self,
        root: &Path,
        file: &Path,
        open: &HashMap<PathBuf, String>,
    ) -> Vec<PathBuf> {
        if let Some(f) = self.facts(file, open)
            && let Some((r, inc)) = &f.includes
            && r == root
        {
            return inc.clone();
        }
        let Some(text) = read(file, open) else {
            return Vec::new();
        };
        let found = include_targets(root, file, &text, open);
        if let Some(f) = self.facts(file, open) {
            f.includes = Some((root.to_path_buf(), found.clone()));
        }
        found
    }

    /// The declarations of `file`, parsed on its own at `version`.
    pub fn outline(
        &mut self,
        file: &Path,
        open: &HashMap<PathBuf, String>,
        version: Version,
    ) -> Rc<Outline> {
        if let Some(f) = self.facts(file, open)
            && let Some((v, o)) = &f.outline
            && *v == version
        {
            return o.clone();
        }
        let o = Rc::new(
            read(file, open)
                .map(|t| Outline::of(&t, version, crate::program::is_lsx(file)))
                .unwrap_or_default(),
        );
        if let Some(f) = self.facts(file, open) {
            f.outline = Some((version, o.clone()));
        }
        o
    }

    /// The include edges of every file of the project rooted at `root` (and `extra`).
    fn edges(
        &mut self,
        root: &Path,
        extra: &Path,
        open: &HashMap<PathBuf, String>,
    ) -> BTreeMap<PathBuf, Vec<PathBuf>> {
        let mut files = self.files(root, open);
        if !files.iter().any(|f| f == extra) {
            files.push(extra.to_path_buf());
        }
        files
            .into_iter()
            .map(|f| {
                let inc = self.includes(root, &f, open);
                (f, inc)
            })
            .collect()
    }

    /// The program roots of `file` in the project rooted at `root` (see [`Roots`]). In a cycle
    /// that no root reaches, the file is its own root.
    pub fn roots(&mut self, root: &Path, file: &Path, open: &HashMap<PathBuf, String>) -> Roots {
        let edges = self.edges(root, file, open);
        let mut includers: HashMap<&Path, Vec<&Path>> = HashMap::new();
        for (from, targets) in &edges {
            for t in targets {
                if t != from {
                    includers
                        .entry(t.as_path())
                        .or_default()
                        .push(from.as_path());
                }
            }
        }
        // Every file reaching `file`, then those of them nothing includes.
        let mut seen: HashSet<&Path> = HashSet::new();
        let mut queue = VecDeque::from([file]);
        while let Some(x) = queue.pop_front() {
            if !seen.insert(x) {
                continue;
            }
            if let Some(by) = includers.get(x) {
                queue.extend(by.iter().copied());
            }
        }
        let mut roots: Vec<PathBuf> = seen
            .iter()
            .filter(|x| includers.get(*x).is_none_or(Vec::is_empty))
            .map(|x| x.to_path_buf())
            .collect();
        if roots.is_empty() {
            roots.push(file.to_path_buf());
        }
        let size = |r: &Path| -> usize {
            let mut seen: HashSet<&Path> = HashSet::new();
            let mut stack = vec![r];
            while let Some(x) = stack.pop() {
                if seen.insert(x)
                    && let Some(next) = edges.get(x)
                {
                    stack.extend(next.iter().map(PathBuf::as_path));
                }
            }
            seen.len()
        };
        let mut sized: Vec<(usize, PathBuf)> = roots.into_iter().map(|r| (size(&r), r)).collect();
        sized.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mut direct: Vec<PathBuf> = includers
            .get(file)
            .map(|v| v.iter().map(|p| p.to_path_buf()).collect())
            .unwrap_or_default();
        direct.sort();
        direct.dedup();
        Roots {
            sizes: sized.iter().map(|(n, _)| *n).collect(),
            roots: sized.into_iter().map(|(_, r)| r).collect(),
            includers: direct,
        }
    }
}

/// The text of a file: the open document, else the file on disk.
fn read(file: &Path, open: &HashMap<PathBuf, String>) -> Option<String> {
    open.get(file)
        .cloned()
        .or_else(|| std::fs::read_to_string(file).ok())
}

/// The targets of the `include("…")` of a text (by lexing it).
fn include_targets(
    root: &Path,
    file: &Path,
    text: &str,
    open: &HashMap<PathBuf, String>,
) -> Vec<PathBuf> {
    let lexed = leekscript_syntax::lexer::lex(text, Version::V4);
    let from = name_of(root, file);
    let mut out = Vec::new();
    for w in lexed.tokens.windows(3) {
        if w[0].kind == TokenKind::Keyword(Keyword::Include)
            && w[1].kind == TokenKind::LParen
            && w[2].kind == TokenKind::Str
            && w[2].text.len() >= 2
        {
            let raw = &w[2].text[1..w[2].text.len() - 1];
            out.push(resolve(root, &from, raw, open));
        }
    }
    out
}

/// The names an include of `name` may designate, in order: as written, then with an extension
/// (`.lsx` first from an lsx file, last otherwise).
pub fn include_candidates(name: &str, from_lsx: bool) -> Vec<String> {
    let mut out = vec![name.to_string()];
    if from_lsx {
        out.push(format!("{name}.lsx"));
    }
    out.extend([format!("{name}.leek"), format!("{name}.ls")]);
    if !from_lsx {
        out.push(format!("{name}.lsx"));
    }
    out
}

/// Resolves an include path written in the file named `from`: as written, else with a
/// `.leek` or `.ls` extension (an open document counts as existing); the path as written
/// when none exists.
fn resolve(root: &Path, from: &str, raw: &str, open: &HashMap<PathBuf, String>) -> PathBuf {
    let name = resolve_relative(from, raw);
    let exact = root.join(&name);
    include_candidates(&name, from.ends_with(".lsx"))
        .into_iter()
        .map(|n| root.join(n))
        .find(|p| open.contains_key(p) || p.is_file())
        .unwrap_or(exact)
}

/// Lists the source files under `root` (breadth first, bounded): sorted, with their stamps;
/// `true` when a bound stopped the walk.
fn walk(root: &Path) -> (Vec<(PathBuf, Option<Stamp>)>, bool) {
    let mut out = Vec::new();
    let mut queue = VecDeque::from([(root.to_path_buf(), 0usize)]);
    let mut entries = 0usize;
    let mut truncated = false;
    'walk: while let Some((dir, depth)) = queue.pop_front() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            entries += 1;
            if entries > MAX_ENTRIES || out.len() >= MAX_FILES {
                truncated = true;
                break 'walk;
            }
            let p = e.path();
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                let name = e.file_name();
                if depth < MAX_DEPTH && !skipped_dir(&name.to_string_lossy()) {
                    queue.push_back((p, depth + 1));
                }
            } else if t.is_file() && is_source(&p) {
                let stamp = e
                    .metadata()
                    .ok()
                    .map(|m| Stamp::Disk(m.modified().ok(), m.len()));
                out.push((p, stamp));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    (out, truncated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ls-graph-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (rel, text) in files {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        dir
    }

    #[test]
    fn roots_through_folders() {
        let dir = project(
            "roots",
            &[
                (
                    "main.ls",
                    "include(\"core/core.ls\")\ninclude(\"search/search\")\n",
                ),
                ("core/core.ls", "include(\"item.ls\")\n"),
                ("core/item.ls", "class Item {}\n"),
                ("search/search.ls", "include(\"brain.ls\")\n"),
                ("search/brain.ls", "Item? x = null\n"),
                ("preview.ls", "include(\"search/brain.ls\")\n"),
                ("alone.ls", "var a = 1\n"),
            ],
        );
        let mut g = IncludeGraph::default();
        let open = HashMap::new();
        let r = g.roots(&dir, &dir.join("search/brain.ls"), &open);
        // main.ls has 5 files, preview.ls 2: main first.
        assert_eq!(r.roots, vec![dir.join("main.ls"), dir.join("preview.ls")]);
        assert_eq!(r.sizes, vec![5, 2]);
        assert_eq!(
            r.includers,
            vec![dir.join("preview.ls"), dir.join("search/search.ls")]
        );
        let r = g.roots(&dir, &dir.join("alone.ls"), &open);
        assert_eq!(r.roots, vec![dir.join("alone.ls")]);
        assert!(r.standalone());
        // An unsaved edit counts: alone.ls now includes item.ls.
        let mut open = HashMap::new();
        open.insert(dir.join("alone.ls"), "include(\"core/item\")\n".to_string());
        let r = g.roots(&dir, &dir.join("core/item.ls"), &open);
        assert_eq!(r.roots, vec![dir.join("main.ls"), dir.join("alone.ls")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cycles_and_outlines() {
        let dir = project(
            "cycle",
            &[
                ("a.ls", "include(\"b.ls\")\nclass A {}\nfunction f() {}\n"),
                ("b.ls", "include(\"a.ls\")\nglobal g = 1\n"),
            ],
        );
        let mut g = IncludeGraph::default();
        let open = HashMap::new();
        let r = g.roots(&dir, &dir.join("a.ls"), &open);
        assert_eq!(r.roots, vec![dir.join("a.ls")]);
        let o = g.outline(&dir.join("a.ls"), &open, Version::V4);
        assert!(o.declares("A") && o.declares("f") && !o.declares("g"));
        assert!(
            g.outline(&dir.join("b.ls"), &open, Version::V4)
                .declares("g")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
