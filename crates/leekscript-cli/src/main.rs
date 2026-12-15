//! `lsc`: the LeekScript command-line tool (unofficial).
//!
//! * `lsc check <files|dirs>`: parse and analyse (includes resolved), print the diagnostics in
//!   a compiler-like format; exit code 1 when there is an error.
//! * `lsc fmt [--check] <files|dirs|->`: format in place (or report what would change).
//! * `lsc run <file>`: compile and run the main block, print the result, operations and log
//!   (`lsc run --plugin <ai.so>`: run a compiled plugin's program instead).
//! * `lsc compile <file> -o <ai.so>`: compile a program (includes resolved) into a native
//!   plugin (`leekscript-aot`).
//! * `lsc lsp`: the language server on stdin/stdout.
//! * `lsc lsx build <file.lsx>`: compile an lsx program to LeekScript 4 and 5.
//! * `lsc manifest validate <file>`: check a host manifest.
//!
//! Settings come from the nearest `leekscript.toml` (see `leekscript_ls::project`); flags
//! override them, and `// @version` / `// @strict` pragmas override both.

mod files;
mod lsx;

use std::collections::HashMap;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use leekscript_aot::{BuildOptions, Plugin, PluginProgram};
use leekscript_host::HostManifest;
use leekscript_ls::project::{self, ProjectConfig};
use leekscript_runtime::LogEntry;
use leekscript_syntax::{Diagnostic, Severity, Version};
use leekscript_vm::{Ai, AiOptions, CompileOptions, Compiled, NoHost, compile_with_includes};

use files::{Project, source_files};

#[derive(Parser)]
#[command(
    name = "lsc",
    version,
    about = "LeekScript toolchain (unofficial): check, format, run, compile, language server"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

/// Language options shared by `check` and `run`.
#[derive(Args, Clone, Default)]
struct LangArgs {
    /// Language version (1 to 5) of files without a `// @version` pragma.
    #[arg(long = "version", value_name = "N", value_parser = clap::value_parser!(u32).range(1..=5))]
    lang_version: Option<u32>,
    /// Strict mode.
    #[arg(long)]
    strict: bool,
    /// Host manifest (JSON); default: from `leekscript.toml` or `.leekscript/manifest.json`.
    #[arg(long, value_name = "FILE")]
    manifest: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// Parse and analyse files (a directory: its programs, i.e. files no other file includes).
    Check {
        /// Files or directories.
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        #[command(flatten)]
        lang: LangArgs,
        /// Do not print warnings.
        #[arg(long)]
        no_warnings: bool,
        /// Check each file as a program of its own, even when other files of the project
        /// include it (by default a file is checked as part of the programs including it,
        /// as the editor does).
        #[arg(long, conflicts_with = "root")]
        standalone: bool,
        /// Check the files as part of the program of this main file (when several programs
        /// include them).
        #[arg(long, value_name = "FILE")]
        root: Option<PathBuf>,
    },
    /// Format files in place (`-`: standard input to standard output).
    Fmt {
        /// Files or directories (`.ls` and `.leek` files), or `-`.
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Do not write: list the files that are not formatted, exit code 1 if any.
        #[arg(long)]
        check: bool,
        /// Language version of files without a pragma.
        #[arg(long = "version", value_name = "N", value_parser = clap::value_parser!(u32).range(1..=5))]
        lang_version: Option<u32>,
    },
    /// Compile and run a program's main block.
    Run {
        /// The program's main file.
        #[arg(required_unless_present = "plugin", conflicts_with = "plugin")]
        file: Option<PathBuf>,
        /// Run the program of this compiled plugin (`lsc compile`) instead.
        #[arg(long, value_name = "PLUGIN")]
        plugin: Option<PathBuf>,
        #[command(flatten)]
        lang: LangArgs,
        /// Operation budget.
        #[arg(long, value_name = "N", default_value_t = 20_000_000)]
        max_ops: i64,
        /// Seed of the random generator.
        #[arg(long, default_value_t = 0)]
        seed: i64,
        /// Profile the operations (interpreted): print the N functions and lines that spent
        /// the most (default 20) to standard error.
        #[arg(long, value_name = "N", num_args = 0..=1, default_missing_value = "20")]
        profile: Option<usize>,
        /// Profile the operations and write the profile as JSON (per function and per line;
        /// the editor extension shows it).
        #[arg(long, value_name = "FILE")]
        profile_out: Option<PathBuf>,
    },
    /// Compile a program (includes resolved) into a native plugin (shared library).
    Compile {
        /// The program's main file.
        file: PathBuf,
        #[command(flatten)]
        lang: LangArgs,
        /// The plugin to write.
        #[arg(short, long, value_name = "FILE")]
        output: PathBuf,
    },
    /// Start the language server on standard input / output.
    Lsp {
        /// Use standard input / output (the only transport; accepted because LSP clients such
        /// as vscode-languageclient pass it).
        #[arg(long)]
        stdio: bool,
        /// The client's process id (accepted, ignored).
        #[arg(long = "clientProcessId", value_name = "PID")]
        client_process_id: Option<String>,
        /// Other arguments of LSP clients: ignored, except the transports other than stdio
        /// (`--socket`, `--pipe`, `--node-ipc`), which are refused.
        #[arg(hide = true, allow_hyphen_values = true, trailing_var_arg = true)]
        rest: Vec<String>,
    },
    /// lsx: compile a program written in the LeekScript superset.
    Lsx {
        #[command(subcommand)]
        command: LsxCommand,
    },
    /// Host manifests.
    Manifest {
        #[command(subcommand)]
        command: ManifestCommand,
    },
}

#[derive(Subcommand)]
enum LsxCommand {
    /// Compile to one bundled file per target version (`<stem>.v4.leek`, `<stem>.v5.leek`,
    /// with `.map.json` source maps), then check each output as the game would.
    Build {
        /// The program's main file.
        file: PathBuf,
        /// Output folder (default: `build/` next to the file).
        #[arg(short, long, value_name = "DIR")]
        output: Option<PathBuf>,
        /// Target version (repeatable; default: 4 and 5).
        #[arg(long = "target", value_name = "N", value_parser = clap::value_parser!(u32).range(4..=5))]
        targets: Vec<u32>,
        /// Value of a `@define` constant, as a literal (repeatable): `-D DEBUG=true`.
        #[arg(short = 'D', long = "define", value_name = "NAME=VALUE")]
        defines: Vec<String>,
        /// Enable a feature for `@cfg("name")` declarations (repeatable).
        #[arg(short = 'F', long = "feature", value_name = "NAME")]
        features: Vec<String>,
        /// Debug build: keep `@debug` code and `assert` checks (the feature `debug`).
        #[arg(long)]
        debug: bool,
        /// Host manifest (JSON); default: from `leekscript.toml` or `.leekscript/manifest.json`.
        #[arg(long, value_name = "FILE")]
        manifest: Option<PathBuf>,
        /// Print the outputs' warnings too.
        #[arg(long)]
        warnings: bool,
        /// Emit the program as written, without the optimisations (inlining, …).
        #[arg(long)]
        no_opt: bool,
        /// The AI runs in strict mode (the optimiser then keeps every static type).
        #[arg(long)]
        strict: bool,
        /// Profiling build: operations per function (and per statement of `@profile`
        /// functions), reported with `debug` at the end of each turn.
        #[arg(long)]
        profile: bool,
        /// Leave the source comments out of the outputs.
        #[arg(long)]
        no_comments: bool,
        /// v4: one file per source module (`perceive/reach.v4.leek`), the main file including
        /// them; v5 stays one bundle.
        #[arg(long)]
        split: bool,
        /// Grammar of the sources (default: 5 for `.lsx` files, 4 for others).
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(4..=5))]
        source: Option<u32>,
    },
}

#[derive(Subcommand)]
enum ManifestCommand {
    /// Check that a manifest parses and is consistent.
    Validate {
        /// The manifest (JSON).
        file: PathBuf,
    },
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Check {
            paths,
            lang,
            no_warnings,
            standalone,
            root,
        } => check(
            &paths,
            &lang,
            &CheckMode {
                no_warnings,
                standalone,
                root,
            },
        ),
        Command::Fmt {
            paths,
            check,
            lang_version,
        } => fmt(&paths, check, lang_version),
        Command::Run {
            file,
            plugin,
            lang,
            max_ops,
            seed,
            profile,
            profile_out,
        } => match (file, plugin) {
            (_, Some(plugin)) => run_plugin(
                &plugin,
                &lang,
                max_ops,
                seed,
                profile,
                profile_out.as_deref(),
            ),
            (Some(file), None) => run(&file, &lang, max_ops, seed, profile, profile_out.as_deref()),
            (None, None) => Err("a file or --plugin is required".into()),
        },
        Command::Compile { file, lang, output } => compile_plugin(&file, &lang, &output),
        Command::Lsp { rest, .. } => match rest.iter().find(|a| {
            ["--socket", "--pipe", "--node-ipc", "--port"]
                .iter()
                .any(|t| a.as_str() == *t || a.starts_with(&format!("{t}=")))
        }) {
            Some(t) => Err(format!(
                "unsupported transport `{t}`: the language server only speaks over stdio"
            )),
            None => leekscript_ls::run_stdio()
                .map(|()| ExitCode::SUCCESS)
                .map_err(|e| e.to_string()),
        },
        Command::Manifest {
            command: ManifestCommand::Validate { file },
        } => validate_manifest(&file),
        Command::Lsx {
            command:
                LsxCommand::Build {
                    file,
                    output,
                    targets,
                    defines,
                    mut features,
                    debug,
                    manifest,
                    warnings,
                    source,
                    no_opt,
                    strict,
                    profile,
                    no_comments,
                    split,
                },
        } => lsx::build(&lsx::BuildArgs {
            no_comments,
            split,
            features: {
                if debug {
                    features.push("debug".into());
                }
                features
            },
            source,
            no_opt,
            strict,
            profile,
            file,
            out_dir: output,
            targets,
            defines,
            manifest,
            warnings,
        }),
    };
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("lsc: {e}");
            ExitCode::from(2)
        }
    }
}

// -- check ------------------------------------------------------------------------------------

/// Terminal colours (only on a terminal).
struct Style {
    color: bool,
}

impl Style {
    fn paint(&self, code: &str, text: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }
}

/// Prints one diagnostic of a compiled program.
fn print_diagnostic(compiled: &Compiled, project: &Project, d: &Diagnostic, style: &Style) {
    let (name, pos) = compiled.locate(d);
    let file = compiled
        .sources
        .files()
        .iter()
        .position(|f| f.name == name)
        .unwrap_or(0);
    let text = compiled.sources.file_text(file);
    let path = project.display_path(name);
    let (label, color) = match d.severity {
        Severity::Error => ("error", "1;31"),
        _ => ("warning", "1;33"),
    };
    println!(
        "{}: {}",
        style.paint(color, &format!("{label}[{}]", d.code.name())),
        style.paint("1", &leekscript_ls::features::message(d))
    );
    println!(
        "  {} {path}:{}:{}",
        style.paint("1;34", "-->"),
        pos.line,
        pos.column + 1
    );
    let line_text = text
        .lines()
        .nth(pos.line.saturating_sub(1) as usize)
        .unwrap_or("");
    let number = pos.line.to_string();
    let gutter = " ".repeat(number.len());
    println!("{} {}", gutter, style.paint("1;34", "|"));
    println!(
        "{} {} {}",
        style.paint("1;34", &number),
        style.paint("1;34", "|"),
        line_text.replace('\t', "    ")
    );
    let prefix: String = line_text
        .encode_utf16()
        .take(pos.column as usize)
        .collect::<Vec<u16>>()
        .iter()
        .map(|&c| if c == u16::from(b'\t') { "    " } else { " " })
        .collect();
    let width = d.span.end.saturating_sub(d.span.start).max(1) as usize;
    let rest = line_text
        .chars()
        .count()
        .saturating_sub(prefix.chars().count());
    let carets = "^".repeat(width.min(rest.max(1)));
    println!(
        "{} {} {prefix}{}",
        gutter,
        style.paint("1;34", "|"),
        style.paint(color, &carets)
    );
    println!();
}

/// Compiles the program whose main file is `file`.
fn compile_file(
    project: &Project,
    file: &Path,
    lang: &LangArgs,
    included: &mut Vec<String>,
) -> Result<Compiled, String> {
    let name = project.name_of(file)?;
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let options = CompileOptions {
        version: project.version(lang.lang_version),
        strict: lang.strict || project.config.strict.unwrap_or(false),
        manifest: project.manifest.as_ref(),
        name: &name,
    };
    let mut resolver = |from: &str, path: &str| {
        let found = project.resolve(from, path);
        if let Some((n, _)) = &found {
            included.push(n.clone());
        }
        found
    };
    Ok(compile_with_includes(&text, &options, &mut resolver))
}

/// How `check` picks the programs.
struct CheckMode {
    no_warnings: bool,
    standalone: bool,
    root: Option<PathBuf>,
}

/// The diagnostics of a program to print: all of them (a program checked as such) or those
/// of some of its files (files checked as part of it).
#[derive(Default)]
struct Shown {
    all: bool,
    files: Vec<String>,
}

fn check(paths: &[PathBuf], lang: &LangArgs, mode: &CheckMode) -> Result<ExitCode, String> {
    let style = Style {
        color: std::io::stdout().is_terminal(),
    };
    let (mut errors, mut warnings, mut programs) = (0, 0, 0);
    let mut graph = leekscript_ls::graph::IncludeGraph::default();
    let open = HashMap::new();
    let pinned = mode
        .root
        .as_ref()
        .map(|r| std::fs::canonicalize(r).map_err(|e| format!("{}: {e}", r.display())))
        .transpose()?;
    for path in paths {
        let project = Project::open(path, lang.manifest.as_deref())?;
        // Each file is checked through the programs including it (as the editor does): the
        // files of the project nothing includes that reach it (itself when nothing does). A
        // program checked for itself shows all its diagnostics, one checked for some of its
        // files only theirs.
        let mut by_root: std::collections::BTreeMap<PathBuf, Shown> = Default::default();
        for f in source_files(path)? {
            let f = std::fs::canonicalize(&f).map_err(|e| format!("{}: {e}", f.display()))?;
            let roots = if mode.standalone {
                vec![f.clone()]
            } else if let Some(r) = &pinned {
                vec![r.clone()]
            } else {
                graph.roots(&project.root, &f, &open).roots
            };
            for r in roots {
                let shown = by_root.entry(r.clone()).or_default();
                if r == f {
                    shown.all = true;
                } else {
                    shown.files.push(project.name_of(&f)?);
                    if !path.is_dir() {
                        eprintln!(
                            "note: {} is checked as part of the program {}",
                            project.display_path(&project.name_of(&f)?),
                            project.display_path(&project.name_of(&r)?)
                        );
                    }
                }
            }
        }
        for (root, shown) in &by_root {
            programs += 1;
            let compiled = compile_file(&project, root, lang, &mut Vec::new())?;
            for d in &compiled.diagnostics {
                if !shown.all {
                    let (name, _) = compiled.locate(d);
                    if !shown.files.iter().any(|f| f == name) {
                        continue;
                    }
                }
                if d.is_error() {
                    errors += 1;
                } else {
                    warnings += 1;
                    if mode.no_warnings {
                        continue;
                    }
                }
                print_diagnostic(&compiled, &project, d, &style);
            }
        }
    }
    let summary =
        format!("{programs} program(s) checked: {errors} error(s), {warnings} warning(s)");
    if errors > 0 {
        eprintln!("{}", style.paint("1;31", &summary));
        Ok(ExitCode::FAILURE)
    } else {
        eprintln!("{summary}");
        Ok(ExitCode::SUCCESS)
    }
}

// -- fmt --------------------------------------------------------------------------------------

/// The class names declared by the files of the project of `path` (its `leekscript.toml`
/// folder, else `folder` — the folder given on the command line — else its own folder): types
/// every file of the project may use.
fn project_classes(
    path: &Path,
    folder: Option<&Path>,
    version: Version,
    cache: &mut HashMap<PathBuf, Vec<String>>,
) -> Vec<String> {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let root = match ProjectConfig::discover(&abs) {
        Some((root, _)) => root,
        None if folder.is_some() => folder
            .and_then(|f| std::fs::canonicalize(f).ok())
            .unwrap_or_else(|| abs.clone()),
        None if abs.is_dir() => abs,
        None => abs.parent().map_or(abs.clone(), Path::to_path_buf),
    };
    cache
        .entry(root.clone())
        .or_insert_with(|| {
            source_files(&root)
                .unwrap_or_default()
                .iter()
                .filter_map(|f| std::fs::read_to_string(f).ok())
                .flat_map(|t| leekscript_fmt::declared_classes(&t, version))
                .collect()
        })
        .clone()
}

/// The formatter options for a file: its project's `[format]` and version.
fn fmt_config(path: &Path, version: Option<u32>) -> leekscript_fmt::Config {
    let config = ProjectConfig::discover(path).map(|(_, c)| c);
    let mut fmt = config
        .as_ref()
        .map(|c| c.format.clone())
        .unwrap_or_default();
    fmt.version = version
        .or_else(|| config.as_ref().and_then(|c| c.version))
        .and_then(Version::from_number)
        .unwrap_or(Version::V4);
    fmt.lsx = path.extension().is_some_and(|e| e == "lsx");
    fmt
}

fn fmt(paths: &[PathBuf], check: bool, version: Option<u32>) -> Result<ExitCode, String> {
    if paths.len() == 1 && paths[0] == Path::new("-") {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
        let config = fmt_config(&cwd, version);
        let classes = project_classes(&cwd, None, config.version, &mut HashMap::new());
        let classes: Vec<&str> = classes.iter().map(String::as_str).collect();
        let out = leekscript_fmt::format_with_classes(&text, &config, &classes)
            .map_err(|e| format!("<stdin>: {e}"))?;
        if check {
            return Ok(if out == text {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        std::io::stdout()
            .write_all(out.as_bytes())
            .map_err(|e| e.to_string())?;
        return Ok(ExitCode::SUCCESS);
    }
    let (mut changed, mut failed, mut total) = (0, 0, 0);
    let mut cache = HashMap::new();
    for path in paths {
        for file in source_files(path)? {
            total += 1;
            let text =
                std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            let config = fmt_config(&file, version);
            let folder = path.is_dir().then_some(path.as_path());
            let classes = project_classes(&file, folder, config.version, &mut cache);
            let classes: Vec<&str> = classes.iter().map(String::as_str).collect();
            match leekscript_fmt::format_with_classes(&text, &config, &classes) {
                Ok(out) if out == text => {}
                Ok(out) => {
                    changed += 1;
                    if check {
                        println!("{}", file.display());
                    } else {
                        std::fs::write(&file, out)
                            .map_err(|e| format!("{}: {e}", file.display()))?;
                    }
                }
                Err(e) => {
                    failed += 1;
                    eprintln!("{}: {e}", file.display());
                }
            }
        }
    }
    let verb = if check {
        "would be reformatted"
    } else {
        "reformatted"
    };
    eprintln!("{total} file(s): {changed} {verb}, {failed} not formatted");
    Ok(if failed > 0 || (check && changed > 0) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

// -- run --------------------------------------------------------------------------------------

fn print_log(entry: &LogEntry) {
    match entry {
        LogEntry::Console { text, .. } => println!("{text}"),
        LogEntry::System {
            error,
            code,
            params,
            trace,
        } => {
            let kind = if *error { "error" } else { "warning" };
            println!("[{kind}] {code:?} {}", params.join(", "));
            if !trace.is_empty() {
                print!("{trace}");
            }
        }
    }
}

fn run(
    file: &Path,
    lang: &LangArgs,
    max_ops: i64,
    seed: i64,
    profile: Option<usize>,
    profile_out: Option<&Path>,
) -> Result<ExitCode, String> {
    let project = Project::open(file, lang.manifest.as_deref())?;
    let compiled = compile_file(&project, file, lang, &mut Vec::new())?;
    let style = Style {
        color: std::io::stdout().is_terminal(),
    };
    for d in compiled.diagnostics.iter().filter(|d| d.is_error()) {
        print_diagnostic(&compiled, &project, d, &style);
    }
    let Ok(mut ai) = Ai::new(
        &compiled,
        &AiOptions {
            seed,
            ..AiOptions::default()
        },
    ) else {
        eprintln!("the program did not compile");
        return Ok(ExitCode::FAILURE);
    };
    ai.ctx_mut().files =
        leekscript_runtime::Files::new(std::rc::Rc::new(files::ProjectFiles(project.root.clone())));
    run_turn(
        ai,
        max_ops,
        profile,
        profile_out.map(|o| (o, Some(project.root.as_path()))),
    )
}

/// Runs the program of a compiled plugin. `lsc` serves no host functions: the plugin is
/// checked against `--manifest` when given, else against the manifest it was compiled for.
fn run_plugin(
    path: &Path,
    lang: &LangArgs,
    max_ops: i64,
    seed: i64,
    profile: Option<usize>,
    profile_out: Option<&Path>,
) -> Result<ExitCode, String> {
    let expected = match &lang.manifest {
        Some(m) => Some(project::load_manifest(m)?.hash()),
        None => Plugin::inspect(path)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .first()
            .and_then(|p| p.manifest_hash),
    };
    let plugin = Plugin::open(path, expected).map_err(|e| format!("{}: {e}", path.display()))?;
    let Some(program) = plugin.program() else {
        return Err(format!("{}: the plugin holds no program", path.display()));
    };
    let ai = program.ai(&AiOptions {
        seed,
        ..AiOptions::default()
    });
    run_turn(ai, max_ops, profile, profile_out.map(|o| (o, None)))
}

/// Compiles a program into a plugin.
fn compile_plugin(file: &Path, lang: &LangArgs, output: &Path) -> Result<ExitCode, String> {
    let project = Project::open(file, lang.manifest.as_deref())?;
    let compiled = compile_file(&project, file, lang, &mut Vec::new())?;
    let style = Style {
        color: std::io::stdout().is_terminal(),
    };
    for d in compiled.diagnostics.iter().filter(|d| d.is_error()) {
        print_diagnostic(&compiled, &project, d, &style);
    }
    let name = project.name_of(file)?;
    let Some(program) = PluginProgram::from_compiled(&name, &compiled) else {
        eprintln!("the program did not compile");
        return Ok(ExitCode::FAILURE);
    };
    let report = leekscript_aot::build(&[program], output, &BuildOptions::default())
        .map_err(|e| e.to_string())?;
    eprintln!(
        "{} -> {}: {}/{} functions compiled, version {}{}",
        file.display(),
        output.display(),
        report.compiled_functions,
        report.functions,
        compiled.version.number(),
        if compiled.strict { " strict" } else { "" }
    );
    Ok(ExitCode::SUCCESS)
}

/// Runs one turn of an AI and prints its log, result and operations.
/// `profile_out`: where to write the profile as JSON, and the project root its file names are
/// relative to.
fn run_turn(
    mut ai: Ai,
    max_ops: i64,
    profile: Option<usize>,
    profile_out: Option<(&Path, Option<&Path>)>,
) -> Result<ExitCode, String> {
    let mut host = NoHost;
    ai.set_profiling(profile.is_some() || profile_out.is_some());
    let turn = ai.run_turn(&mut host, max_ops);
    if let Some(p) = ai.take_profile() {
        if let Some(top) = profile {
            print_profile(&p, top);
        }
        if let Some((out, root)) = profile_out {
            std::fs::write(out, profile_json(&p, root))
                .map_err(|e| format!("{}: {e}", out.display()))?;
        }
    }
    for l in &turn.logs {
        print_log(l);
    }
    let pending: Vec<LogEntry> = std::mem::take(&mut ai.ctx_mut().log.entries);
    for l in &pending {
        print_log(l);
    }
    let code = match &turn.error {
        None => {
            ai.ctx_mut().ops.set_limit(i64::MAX / 2);
            let rendered = ai.with_runtime(&mut host, |h| {
                leekscript_runtime::render::export(h, &turn.result)
            });
            match rendered {
                Ok(s) => println!("result: {}", s.to_string_lossy()),
                Err(e) => println!("result: <{e}>"),
            }
            ExitCode::SUCCESS
        }
        Some(e) => {
            println!("error: {e}");
            if let Some(t) = &turn.trace {
                print!("{t}");
            }
            ExitCode::FAILURE
        }
    };
    println!("operations: {}", turn.ops);
    Ok(code)
}

/// A JSON string.
fn json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A profile as JSON: `{ root, total, files, functions: [{ name, file, line, calls, self,
/// inclusive }], lines: [{ file, line, function, hits, self, inclusive }] }` (`file`: an
/// index into `files`, names relative to `root`).
fn profile_json(p: &leekscript_vm::profile::Profile, root: Option<&Path>) -> String {
    let files: Vec<String> = p.files.iter().map(|f| json_str(f)).collect();
    let functions: Vec<String> = p
        .functions
        .iter()
        .map(|f| {
            let file = p
                .files
                .iter()
                .position(|x| *x == f.file)
                .map_or("null".to_string(), |i| i.to_string());
            format!(
                "{{\"name\":{},\"file\":{file},\"line\":{},\"calls\":{},\"self\":{},\"inclusive\":{}}}",
                json_str(&f.name),
                f.line,
                f.calls,
                f.self_ops,
                f.inclusive_ops
            )
        })
        .collect();
    let lines: Vec<String> = p
        .lines
        .iter()
        .map(|l| {
            format!(
                "{{\"file\":{},\"line\":{},\"function\":{},\"hits\":{},\"self\":{},\"inclusive\":{}}}",
                l.file, l.line, l.function, l.hits, l.self_ops, l.inclusive_ops
            )
        })
        .collect();
    format!(
        "{{\"root\":{},\"total\":{},\"files\":[{}],\"functions\":[{}],\"lines\":[{}]}}\n",
        root.map_or("null".to_string(), |r| json_str(&r.to_string_lossy())),
        p.total,
        files.join(","),
        functions.join(","),
        lines.join(",")
    )
}

/// The `top` functions and lines of a profile by self operations, to standard error.
fn print_profile(p: &leekscript_vm::profile::Profile, top: usize) {
    let share = |n: i64| 100.0 * n as f64 / p.total.max(1) as f64;
    eprintln!("profile: {} operations", p.total);
    eprintln!(
        "{:>12} {:>6} {:>12} {:>6} {:>8}  function",
        "self", "%", "inclusive", "%", "calls"
    );
    let mut functions: Vec<_> = p.functions.iter().collect();
    functions.sort_by_key(|f| std::cmp::Reverse(f.self_ops));
    for f in functions.iter().take(top) {
        let at = if f.line == 0 {
            String::new()
        } else {
            format!("  ({}:{})", f.file, f.line)
        };
        eprintln!(
            "{:>12} {:>6.2} {:>12} {:>6.2} {:>8}  {}{at}",
            f.self_ops,
            share(f.self_ops),
            f.inclusive_ops,
            share(f.inclusive_ops),
            f.calls,
            f.name
        );
    }
    eprintln!(
        "{:>12} {:>6} {:>12} {:>8}  line",
        "self", "%", "inclusive", "hits"
    );
    let mut lines: Vec<_> = p.lines.iter().collect();
    lines.sort_by_key(|l| std::cmp::Reverse(l.self_ops));
    for l in lines.iter().take(top) {
        eprintln!(
            "{:>12} {:>6.2} {:>12} {:>8}  {}:{} ({})",
            l.self_ops,
            share(l.self_ops),
            l.inclusive_ops,
            l.hits,
            p.files.get(l.file).map_or("", String::as_str),
            l.line,
            p.functions[l.function].name
        );
    }
}

// -- manifest ---------------------------------------------------------------------------------

fn validate_manifest(file: &Path) -> Result<ExitCode, String> {
    let m: HostManifest = project::load_manifest(file)?;
    println!(
        "{}: valid manifest `{}` {} ({} functions, {} constants, hash {})",
        file.display(),
        m.name,
        m.version,
        m.functions.len(),
        m.constants.len(),
        m.hash()
    );
    Ok(ExitCode::SUCCESS)
}
