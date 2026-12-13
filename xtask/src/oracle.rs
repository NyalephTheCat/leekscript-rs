//! `cargo xtask oracle <command>`: the Java oracle, the reference LeekScript implementation driven
//! by our own runner (`oracle/src`). Upstream sources are fetched (or copied from a local
//! checkout) into `oracle/build` at build time and never committed: see `oracle/README.md`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Main class of our runner.
const RUNNER_MAIN: &str = "oracle.OracleRunner";

/// Java release used when upstream's build.gradle does not say.
const DEFAULT_JAVA_RELEASE: &str = "25";

/// Consecutive crashes after which a worker gives up.
const MAX_CONSECUTIVE_CRASHES: usize = 3;

#[derive(Subcommand)]
pub enum OracleCommand {
    /// Fetch upstream, download its dependencies, compile it and the runner.
    Build(BuildArgs),
    /// Run JSON Lines requests through the oracle (builds first if needed).
    Run {
        /// Requests, one JSON object per line.
        #[arg(long)]
        input: PathBuf,
        /// Responses, one JSON object per line, in request order.
        #[arg(long)]
        output: PathBuf,
        #[command(flatten)]
        exec: ExecArgs,
    },
    /// Run one snippet and print the oracle's response.
    Eval {
        /// LeekScript source.
        code: String,
        /// Language version.
        #[arg(long, default_value_t = 4)]
        version: u8,
        /// Strict mode.
        #[arg(long)]
        strict: bool,
        /// Operation limit (default: unlimited, as in the official tests).
        #[arg(long)]
        max_ops: Option<u64>,
        /// Seed of the AI's random generator.
        #[arg(long, default_value_t = 0)]
        seed: i64,
        #[command(flatten)]
        exec: ExecArgs,
    },
    /// Run the conformance cases through the oracle and report the agreement rate.
    Conformance {
        /// Cases extracted by `cargo xtask conformance` (default: `conformance/cases.json`).
        #[arg(long)]
        cases: Option<PathBuf>,
        /// Versions to run each applicable case at.
        #[arg(long, value_delimiter = ',', default_value = "4,5")]
        versions: Vec<u8>,
        #[command(flatten)]
        exec: ExecArgs,
    },
}

#[derive(Args, Default)]
pub struct BuildArgs {
    /// Local checkout of upstream to copy (its working tree, uncommitted changes included).
    #[arg(long, conflicts_with = "commit")]
    upstream: Option<PathBuf>,
    /// Full commit sha to clone (default: the one pinned in `oracle/upstream.lock`).
    #[arg(long)]
    commit: Option<String>,
    /// Record the built commit in `oracle/upstream.lock`.
    #[arg(long)]
    pin: bool,
}

#[derive(Args)]
pub struct ExecArgs {
    /// Runner processes in parallel.
    #[arg(long, default_value_t = default_jobs())]
    jobs: usize,
    /// Wall-clock limit per request, in milliseconds.
    #[arg(long, default_value_t = 10_000)]
    timeout_ms: u64,
}

fn default_jobs() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 3).clamp(1, 4))
}

pub fn main(command: OracleCommand) -> Result<()> {
    let paths = Paths::new();
    match command {
        OracleCommand::Build(args) => {
            let state = build(&paths, &args)?;
            println!("oracle built from {} ({})", state.commit, state.origin);
            Ok(())
        }
        OracleCommand::Run {
            input,
            output,
            exec,
        } => {
            let text = fs::read_to_string(&input)
                .with_context(|| format!("reading {}", input.display()))?;
            let requests: Vec<String> = text
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(str::to_owned)
                .collect();
            let state = ensure_built(&paths)?;
            let responses = run_requests(&paths, &state, &requests, &exec)?;
            let mut out = responses.join("\n");
            out.push('\n');
            fs::write(&output, out).with_context(|| format!("writing {}", output.display()))?;
            println!("{} responses -> {}", responses.len(), output.display());
            Ok(())
        }
        OracleCommand::Eval {
            code,
            version,
            strict,
            max_ops,
            seed,
            exec,
        } => {
            let mut request = json!({ "id": 0, "code": code, "version": version,
                                      "strict": strict, "seed": seed });
            if let Some(max_ops) = max_ops {
                request["max_ops"] = json!(max_ops);
            }
            let state = ensure_built(&paths)?;
            let exec = ExecArgs { jobs: 1, ..exec };
            let responses = run_requests(&paths, &state, &[request.to_string()], &exec)?;
            let value: Value = serde_json::from_str(&responses[0])?;
            println!("{}", serde_json::to_string_pretty(&value)?);
            Ok(())
        }
        OracleCommand::Conformance {
            cases,
            versions,
            exec,
        } => {
            let cases = cases.unwrap_or_else(|| paths.root.join("conformance/cases.json"));
            conformance(&paths, &cases, &versions, &exec)
        }
    }
}

/// Where everything lives.
struct Paths {
    root: PathBuf,
    oracle: PathBuf,
    build: PathBuf,
}

impl Paths {
    fn new() -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap_or(Path::new("."))
            .to_path_buf();
        let oracle = root.join("oracle");
        let build = oracle.join("build");
        Self {
            root,
            oracle,
            build,
        }
    }

    fn lock(&self) -> PathBuf {
        self.oracle.join("upstream.lock")
    }

    fn state(&self) -> PathBuf {
        self.build.join("current.json")
    }
}

/// What `build` produced, saved in `oracle/build/current.json`.
#[derive(Serialize, Deserialize)]
struct BuildState {
    commit: String,
    origin: String,
    key: String,
    upstream_classes: PathBuf,
    libs: Vec<PathBuf>,
    runner_hash: String,
    runner_classes: PathBuf,
}

impl BuildState {
    fn classpath(&self) -> Result<OsString> {
        let entries = [&self.runner_classes, &self.upstream_classes]
            .into_iter()
            .chain(&self.libs);
        Ok(std::env::join_paths(entries)?)
    }
}

/// `oracle/upstream.lock`: `key = value` lines.
struct Lock {
    url: String,
    commit: String,
}

impl Lock {
    fn read(path: &Path) -> Result<Self> {
        let text =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut fields = BTreeMap::new();
        for line in text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let (key, value) = line
                .split_once('=')
                .with_context(|| format!("bad line in lock: {line}"))?;
            fields.insert(key.trim().to_owned(), value.trim().to_owned());
        }
        let mut take = |k: &str| {
            fields
                .remove(k)
                .with_context(|| format!("`{k}` missing from {}", path.display()))
        };
        Ok(Self {
            url: take("url")?,
            commit: take("commit")?,
        })
    }

    fn pin(path: &Path, commit: &str) -> Result<()> {
        let text = fs::read_to_string(path)?;
        let lines: Vec<String> = text
            .lines()
            .map(|l| {
                if l.trim_start().starts_with("commit") {
                    format!("commit = {commit}")
                } else {
                    l.to_owned()
                }
            })
            .collect();
        fs::write(path, lines.join("\n") + "\n")?;
        Ok(())
    }
}

/// An upstream source tree in `oracle/build/upstream/<key>`.
struct Snapshot {
    key: String,
    commit: String,
    origin: String,
    dir: PathBuf,
}

fn build(paths: &Paths, args: &BuildArgs) -> Result<BuildState> {
    fs::create_dir_all(&paths.build)?;
    let lock = Lock::read(&paths.lock())?;
    let snapshot = match &args.upstream {
        Some(dir) => snapshot_local(paths, dir)?,
        None => snapshot_clone(
            paths,
            &lock.url,
            args.commit.as_deref().unwrap_or(&lock.commit),
        )?,
    };
    let deps = read_deps(&paths.oracle.join("deps.txt"))?;
    check_gradle_deps(&snapshot.dir, &deps);
    let libs = fetch_deps(paths, &deps)?;
    let release = java_release(&snapshot.dir);
    let upstream_classes = compile_upstream(paths, &snapshot, &libs, &release)?;
    let (runner_hash, runner_classes) =
        compile_runner(paths, &snapshot.key, &upstream_classes, &libs, &release)?;
    let state = BuildState {
        commit: snapshot.commit.clone(),
        origin: snapshot.origin,
        key: snapshot.key,
        upstream_classes,
        libs,
        runner_hash,
        runner_classes,
    };
    fs::write(paths.state(), serde_json::to_string_pretty(&state)?)?;
    if args.pin {
        Lock::pin(&paths.lock(), &state.commit)?;
        println!("pinned {} in {}", state.commit, paths.lock().display());
    } else if state.commit != lock.commit {
        eprintln!(
            "note: built {} but {} pins {} (pass --pin to update it)",
            state.commit,
            paths.lock().display(),
            lock.commit
        );
    }
    Ok(state)
}

/// The current build, building it (pinned commit) or recompiling a changed runner as needed.
fn ensure_built(paths: &Paths) -> Result<BuildState> {
    let Ok(text) = fs::read_to_string(paths.state()) else {
        eprintln!("oracle not built yet: building the pinned commit");
        return build(paths, &BuildArgs::default());
    };
    let mut state: BuildState = serde_json::from_str(&text)?;
    // A build of another commit (`--commit`, `--upstream`) stays current until the next build:
    // say so, results then are not the pinned commit's.
    if let Ok(lock) = Lock::read(&paths.lock())
        && lock.commit != state.commit
    {
        eprintln!(
            "warning: the oracle build is {} but oracle/upstream.lock pins {}: \
             run `cargo xtask oracle build` to use the pinned commit",
            &state.commit[..state.commit.len().min(12)],
            &lock.commit[..lock.commit.len().min(12)],
        );
    }
    ensure!(
        state.upstream_classes.is_dir(),
        "{} is gone: run `cargo xtask oracle build`",
        state.upstream_classes.display()
    );
    if runner_hash(paths, &state.key)? != state.runner_hash {
        let snapshot_dir = paths.build.join("upstream").join(&state.key);
        let release = java_release(&snapshot_dir);
        let (hash, classes) = compile_runner(
            paths,
            &state.key,
            &state.upstream_classes,
            &state.libs,
            &release,
        )?;
        state.runner_hash = hash;
        state.runner_classes = classes;
        fs::write(paths.state(), serde_json::to_string_pretty(&state)?)?;
    }
    Ok(state)
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .context("running git")?;
    ensure!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A new, empty directory under `parent` (never an existing one).
fn fresh_dir(parent: &Path, stem: &str) -> Result<PathBuf> {
    fs::create_dir_all(parent)?;
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let dir = parent.join(format!(".tmp-{stem}-{}-{nanos}", std::process::id()));
    fs::create_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// Copies a local checkout's working tree (tracked and untracked, not ignored files).
fn snapshot_local(paths: &Paths, checkout: &Path) -> Result<Snapshot> {
    let checkout = checkout
        .canonicalize()
        .with_context(|| format!("no checkout at {}", checkout.display()))?;
    let commit = git(&checkout, &["rev-parse", "HEAD"])?.trim().to_owned();
    let dirty = !git(&checkout, &["status", "--porcelain"])?
        .trim()
        .is_empty();
    let key = if dirty {
        let secs = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        format!("{}-dirty-{secs}", &commit[..12])
    } else {
        commit[..12].to_owned()
    };
    let origin = format!(
        "copy of {}{}",
        checkout.display(),
        if dirty { " (uncommitted changes)" } else { "" }
    );
    let parent = paths.build.join("upstream");
    let dir = parent.join(&key);
    if !dir.exists() {
        let tmp = fresh_dir(&parent, &key)?;
        let files = git(
            &checkout,
            &[
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ],
        )?;
        for file in files.split('\0').filter(|f| !f.is_empty()) {
            let from = checkout.join(file);
            if !from.is_file() {
                continue; // deleted in the working tree
            }
            let to = tmp.join(file);
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&from, &to).with_context(|| format!("copying {}", from.display()))?;
        }
        fs::rename(&tmp, &dir)?;
    }
    Ok(Snapshot {
        key,
        commit,
        origin,
        dir,
    })
}

/// Fetches one commit of the upstream repository.
fn snapshot_clone(paths: &Paths, url: &str, commit: &str) -> Result<Snapshot> {
    ensure!(
        commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "--commit needs a full 40-character sha, got `{commit}`"
    );
    let key = commit[..12].to_owned();
    let parent = paths.build.join("upstream");
    let dir = parent.join(&key);
    if !dir.exists() {
        let tmp = fresh_dir(&parent, &key)?;
        git(&tmp, &["init", "--quiet"])?;
        if git(&tmp, &["fetch", "--quiet", "--depth", "1", url, commit]).is_err() {
            git(
                &tmp,
                &[
                    "fetch",
                    "--quiet",
                    url,
                    "+refs/heads/*:refs/remotes/upstream/*",
                ],
            )?;
        }
        git(&tmp, &["checkout", "--quiet", "--detach", commit])?;
        fs::rename(&tmp, &dir)?;
    }
    Ok(Snapshot {
        key,
        commit: commit.to_owned(),
        origin: format!("clone of {url}"),
        dir,
    })
}

/// One line of `oracle/deps.txt`.
struct Dep {
    group: String,
    artifact: String,
    version: String,
    sha256: String,
}

fn read_deps(path: &Path) -> Result<Vec<Dep>> {
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|line| {
            let (coords, sha256) = line
                .split_once(' ')
                .with_context(|| format!("bad dep line: {line}"))?;
            let mut parts = coords.split(':');
            let (Some(group), Some(artifact), Some(version), None) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                bail!("bad coordinates: {coords}");
            };
            Ok(Dep {
                group: group.to_owned(),
                artifact: artifact.to_owned(),
                version: version.to_owned(),
                sha256: sha256.trim().to_owned(),
            })
        })
        .collect()
}

/// Warns when upstream's build.gradle names main dependencies `deps.txt` does not cover.
fn check_gradle_deps(upstream: &Path, deps: &[Dep]) {
    let Ok(gradle) = fs::read_to_string(upstream.join("build.gradle")) else {
        eprintln!("warning: no build.gradle in upstream, cannot check oracle/deps.txt");
        return;
    };
    for line in gradle
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("implementation "))
    {
        let Some(coords) = line.split(['\'', '"']).nth(1) else {
            continue;
        };
        let mut parts = coords.split(':');
        let (_, artifact, version) = (parts.next(), parts.next().unwrap_or(""), parts.next());
        let covered = if line.contains("platform(") {
            // A BOM: its version must be the one of the pinned artifacts it governs
            version.is_some_and(|v| deps.iter().any(|d| d.version == v))
        } else {
            deps.iter()
                .any(|d| d.artifact == artifact && version.is_none_or(|v| d.version == v))
        };
        if !covered {
            eprintln!(
                "warning: upstream build.gradle has `{line}`, not covered by oracle/deps.txt"
            );
        }
    }
}

/// `sourceCompatibility = JavaVersion.VERSION_NN` of upstream's build.gradle.
fn java_release(upstream: &Path) -> String {
    fs::read_to_string(upstream.join("build.gradle"))
        .ok()
        .and_then(|g| {
            let line = g.lines().find(|l| l.contains("sourceCompatibility"))?;
            let version = line.split("VERSION_").nth(1)?;
            let digits: String = version.chars().take_while(char::is_ascii_digit).collect();
            (!digits.is_empty()).then_some(digits)
        })
        .unwrap_or_else(|| DEFAULT_JAVA_RELEASE.to_owned())
}

fn sha256(path: &Path) -> Result<String> {
    let out = Command::new("sha256sum")
        .arg(path)
        .output()
        .context("running sha256sum")?;
    ensure!(out.status.success(), "sha256sum {} failed", path.display());
    Ok(String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_owned())
}

fn fetch_deps(paths: &Paths, deps: &[Dep]) -> Result<Vec<PathBuf>> {
    let lib = paths.build.join("lib");
    fs::create_dir_all(&lib)?;
    let mut jars = Vec::new();
    for dep in deps {
        let jar = lib.join(format!("{}-{}.jar", dep.artifact, dep.version));
        if !(jar.is_file() && sha256(&jar)? == dep.sha256) {
            let url = format!(
                "https://repo1.maven.org/maven2/{}/{a}/{v}/{a}-{v}.jar",
                dep.group.replace('.', "/"),
                a = dep.artifact,
                v = dep.version
            );
            eprintln!("downloading {url}");
            let part = jar.with_extension("jar.part");
            let status = Command::new("curl")
                .args(["-fsSL", "-o"])
                .arg(&part)
                .arg(&url)
                .status()?;
            ensure!(status.success(), "downloading {url} failed");
            let got = sha256(&part)?;
            ensure!(
                got == dep.sha256,
                "{url}: sha256 {got}, expected {}",
                dep.sha256
            );
            fs::rename(&part, &jar)?;
        }
        jars.push(jar);
    }
    Ok(jars)
}

fn java_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            java_files(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "java") {
            out.push(path);
        }
    }
    Ok(())
}

/// Copies a directory tree into `to` (overwriting).
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let path = entry?.path();
        let target = to.join(path.file_name().unwrap_or_default());
        if path.is_dir() {
            copy_tree(&path, &target)?;
        } else {
            fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

/// Runs javac on `sources` into a fresh directory, renamed to `out` on success.
fn javac(sources: &[PathBuf], classpath: &[&Path], release: &str, out: &Path) -> Result<()> {
    let parent = out.parent().context("output without parent")?;
    let stem = out
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let tmp = fresh_dir(parent, &stem)?;
    let argfile = parent.join(format!("{stem}.sources"));
    let list: Vec<String> = sources
        .iter()
        .map(|p| format!("\"{}\"", p.display()))
        .collect();
    fs::write(&argfile, list.join("\n"))?;
    let status = Command::new(javac_binary())
        .args([
            "--release",
            release,
            "-encoding",
            "UTF-8",
            "-nowarn",
            "-proc:none",
            "-d",
        ])
        .arg(&tmp)
        .arg("-cp")
        .arg(std::env::join_paths(classpath)?)
        .arg(format!("@{}", argfile.display()))
        .status()
        .context("running javac")?;
    ensure!(status.success(), "javac failed ({} sources)", sources.len());
    fs::rename(&tmp, out)?;
    Ok(())
}

fn compile_upstream(
    paths: &Paths,
    snapshot: &Snapshot,
    libs: &[PathBuf],
    release: &str,
) -> Result<PathBuf> {
    let out = paths.build.join("classes").join(&snapshot.key);
    if out.is_dir() {
        return Ok(out);
    }
    let mut sources = Vec::new();
    java_files(&snapshot.dir.join("src/main/java"), &mut sources)?;
    eprintln!(
        "compiling {} upstream sources ({})",
        sources.len(),
        snapshot.key
    );
    let classpath: Vec<&Path> = libs.iter().map(PathBuf::as_path).collect();
    javac(&sources, &classpath, release, &out)?;
    let resources = snapshot.dir.join("src/main/resources");
    if resources.is_dir() {
        copy_tree(&resources, &out)?;
    }
    Ok(out)
}

/// Hash of our runner's sources and the upstream build it is compiled against.
fn runner_hash(paths: &Paths, key: &str) -> Result<String> {
    let mut sources = Vec::new();
    java_files(&paths.oracle.join("src"), &mut sources)?;
    sources.sort();
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    for source in &sources {
        source
            .strip_prefix(&paths.oracle)
            .unwrap_or(source)
            .hash(&mut hasher);
        fs::read(source)?.hash(&mut hasher);
    }
    Ok(format!("{:016x}", hasher.finish()))
}

fn compile_runner(
    paths: &Paths,
    key: &str,
    upstream_classes: &Path,
    libs: &[PathBuf],
    release: &str,
) -> Result<(String, PathBuf)> {
    let hash = runner_hash(paths, key)?;
    let out = paths.build.join("runner").join(format!("{key}-{hash}"));
    if !out.is_dir() {
        let mut sources = Vec::new();
        java_files(&paths.oracle.join("src"), &mut sources)?;
        eprintln!("compiling the oracle runner");
        let classpath: Vec<&Path> = std::iter::once(upstream_classes)
            .chain(libs.iter().map(PathBuf::as_path))
            .collect();
        javac(&sources, &classpath, release, &out)?;
    }
    Ok((hash, out))
}

fn java_home_binary(name: &str) -> PathBuf {
    match std::env::var_os("JAVA_HOME") {
        Some(home) => Path::new(&home).join("bin").join(name),
        None => PathBuf::from(name),
    }
}

fn java_binary() -> PathBuf {
    java_home_binary("java")
}

fn javac_binary() -> PathBuf {
    java_home_binary("javac")
}

/// JVM options: `ORACLE_JAVA_OPTS` (whitespace-separated) or a 2 GiB heap.
fn java_opts() -> Vec<String> {
    std::env::var("ORACLE_JAVA_OPTS")
        .map(|o| o.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_else(|_| vec!["-Xmx2g".to_owned()])
}

/// One runner process, working in its own directory (the compiler writes under `./ai`).
struct Worker {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl Worker {
    fn spawn(state: &BuildState, dir: &Path, timeout_ms: u64) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let log = fs::File::options()
            .create(true)
            .append(true)
            .open(dir.join("stderr.log"))?;
        let mut child = Command::new(java_binary())
            .args(java_opts())
            .arg("-cp")
            .arg(state.classpath()?)
            .arg(RUNNER_MAIN)
            .arg("--timeout-ms")
            .arg(timeout_ms.to_string())
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(log)
            .spawn()
            .context("starting java")?;
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().context("no stdout")?);
        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }

    /// The response line, or `None` if the process died.
    fn request(&mut self, line: &str) -> Option<String> {
        let stdin = self.stdin.as_mut()?;
        writeln!(stdin, "{line}").ok()?;
        stdin.flush().ok()?;
        let mut response = String::new();
        match self.stdout.read_line(&mut response) {
            Ok(n) if n > 0 => Some(response.trim_end().to_owned()),
            _ => None,
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if self.child.wait().is_err() {
            let _ = self.child.kill();
        }
    }
}

/// The response for a request whose process died.
fn crash_response(request: &str) -> String {
    let id = serde_json::from_str::<Value>(request)
        .ok()
        .and_then(|v| v.get("id").cloned())
        .unwrap_or(Value::Null);
    json!({
        "id": id, "result": null, "errors": [], "warnings": [], "ops": null, "ram": null,
        "exception": "ORACLE_CRASH"
    })
    .to_string()
}

/// Runs requests on `exec.jobs` runner processes; responses in request order.
fn run_requests(
    paths: &Paths,
    state: &BuildState,
    requests: &[String],
    exec: &ExecArgs,
) -> Result<Vec<String>> {
    let total = requests.len();
    let jobs = exec.jobs.clamp(1, total.max(1));
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let responses = Mutex::new(vec![String::new(); total]);
    let progress = total > 50;
    std::thread::scope(|scope| -> Result<()> {
        let handles: Vec<_> = (0..jobs)
            .map(|job| {
                let (next, done, responses) = (&next, &done, &responses);
                scope.spawn(move || -> Result<()> {
                    let dir = paths.build.join("work").join(job.to_string());
                    let mut worker: Option<Worker> = None;
                    let mut crashes = 0;
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= total {
                            return Ok(());
                        }
                        let current = match worker.as_mut() {
                            Some(w) => w,
                            None => worker.insert(Worker::spawn(state, &dir, exec.timeout_ms)?),
                        };
                        let response = match current.request(&requests[i]) {
                            Some(response) => {
                                crashes = 0;
                                if response.contains("\"fatal\":true") {
                                    worker = None;
                                }
                                response
                            }
                            None => {
                                worker = None;
                                crashes += 1;
                                ensure!(
                                    crashes < MAX_CONSECUTIVE_CRASHES,
                                    "the runner keeps dying, see {}",
                                    dir.join("stderr.log").display()
                                );
                                crash_response(&requests[i])
                            }
                        };
                        responses.lock().map_err(|_| anyhow::anyhow!("poisoned"))?[i] = response;
                        let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                        if progress && (n % 500 == 0 || n == total) {
                            eprintln!("{n}/{total}");
                        }
                    }
                })
            })
            .collect();
        for handle in handles {
            handle
                .join()
                .map_err(|_| anyhow::anyhow!("worker panicked"))??;
        }
        Ok(())
    })?;
    responses
        .into_inner()
        .map_err(|_| anyhow::anyhow!("poisoned"))
}

/// A conformance case, as written by `cargo xtask conformance`.
#[derive(Deserialize)]
struct Case {
    id: String,
    min_version: u8,
    max_version: u8,
    strict: bool,
    code: String,
    expect: Expect,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Expect {
    Equals(String),
    Error(String),
    Warning(String),
    Ops(u64),
    Almost(f64, Option<f64>),
}

impl Expect {
    fn kind(&self) -> &'static str {
        match self {
            Self::Equals(_) => "equals",
            Self::Error(_) => "error",
            Self::Warning(_) => "warning",
            Self::Ops(_) => "ops",
            Self::Almost(..) => "almost",
        }
    }
}

#[derive(Deserialize)]
struct Response {
    result: Option<String>,
    #[serde(default)]
    errors: Vec<Diagnostic>,
    #[serde(default)]
    warnings: Vec<Diagnostic>,
    ops: Option<u64>,
    exception: Option<String>,
}

#[derive(Deserialize)]
struct Diagnostic {
    code: String,
    #[serde(default)]
    params: Vec<String>,
}

impl Response {
    /// Compilation failed: the first error is the one it failed on.
    fn compile_error(&self) -> Option<&Diagnostic> {
        if self.result.is_none() && self.exception.is_none() {
            self.errors.first()
        } else {
            None
        }
    }

    /// The string the official tests compare `equals` against: the exported value, or what
    /// their harness puts in its place on failure (the error's name, plus the parameters of a
    /// compilation error).
    fn test_string(&self) -> Option<String> {
        if let Some(result) = &self.result {
            return Some(result.clone());
        }
        if let Some(exception) = &self.exception {
            return Some(exception.clone());
        }
        self.compile_error()
            .map(|e| format!("{} [{}]", e.code, e.params.join(", ")))
    }

    /// Does this response satisfy the official test's check?
    fn agrees(&self, expect: &Expect) -> bool {
        match expect {
            Expect::Equals(expected) => self.test_string().as_deref() == Some(expected.as_str()),
            // The harness records a successful run as `Error.NONE`
            Expect::Error(kind) if kind == "NONE" => {
                self.exception.is_none() && self.compile_error().is_none()
            }
            Expect::Error(kind) => {
                self.exception.as_deref() == Some(kind.as_str())
                    || self.compile_error().is_some_and(|e| &e.code == kind)
            }
            Expect::Warning(kind) => {
                self.compile_error().is_none()
                    && self.exception.as_deref() != Some("ORACLE_CRASH")
                    && self.warnings.first().is_some_and(|w| &w.code == kind)
            }
            Expect::Ops(n) => self.ops.unwrap_or(0) == *n,
            Expect::Almost(value, delta) => self
                .result
                .as_deref()
                .and_then(|r| r.parse::<f64>().ok())
                .is_some_and(|r| (r - value).abs() < delta.unwrap_or(1e-10)),
        }
    }
}

fn conformance(paths: &Paths, cases_path: &Path, versions: &[u8], exec: &ExecArgs) -> Result<()> {
    let text = fs::read_to_string(cases_path)
        .with_context(|| format!("reading {}", cases_path.display()))?;
    let cases: Vec<Case> = serde_json::from_str(&text)?;
    let mut runs = Vec::new();
    let mut requests = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        for &version in versions
            .iter()
            .filter(|&&v| case.min_version <= v && v <= case.max_version)
        {
            requests.push(
                json!({ "id": format!("{}#{index}@v{version}", case.id), "code": case.code,
                        "version": version, "strict": case.strict })
                .to_string(),
            );
            runs.push((case, version));
        }
    }
    let state = ensure_built(paths)?;
    let responses = run_requests(paths, &state, &requests, exec)?;

    let out_dir = paths.build.join("conformance");
    fs::create_dir_all(&out_dir)?;
    let mut tally: BTreeMap<(u8, &str), (usize, usize)> = BTreeMap::new();
    let mut mismatches = String::new();
    for ((case, version), line) in runs.iter().zip(&responses) {
        let response: Response =
            serde_json::from_str(line).with_context(|| format!("bad response: {line}"))?;
        let ok = response.agrees(&case.expect);
        let entry = tally.entry((*version, case.expect.kind())).or_default();
        entry.1 += 1;
        if ok {
            entry.0 += 1;
        } else {
            let record = json!({
                "id": case.id, "version": version, "strict": case.strict, "code": case.code,
                "expect": case.expect, "response": serde_json::from_str::<Value>(line)?,
            });
            mismatches.push_str(&record.to_string());
            mismatches.push('\n');
        }
    }
    fs::write(out_dir.join("responses.jsonl"), responses.join("\n") + "\n")?;
    let mismatch_path = out_dir.join("mismatches.jsonl");
    fs::write(&mismatch_path, mismatches)?;

    let percent = |a: usize, t: usize| {
        if t == 0 {
            100.0
        } else {
            100.0 * a as f64 / t as f64
        }
    };
    println!(
        "{:<8} {:<8} {:>7} {:>7} {:>8}",
        "version", "kind", "agree", "total", "rate"
    );
    for &version in versions {
        let (mut agree, mut total) = (0, 0);
        for ((v, kind), (a, t)) in tally.iter().filter(|((v, _), _)| *v == version) {
            println!("v{v:<7} {kind:<8} {a:>7} {t:>7} {:>7.2}%", percent(*a, *t));
            agree += a;
            total += t;
        }
        println!(
            "v{version:<7} {:<8} {agree:>7} {total:>7} {:>7.2}%",
            "all",
            percent(agree, total)
        );
    }
    println!("mismatches -> {}", mismatch_path.display());
    Ok(())
}
