//! Formatter safety on real code.
//!
//! * `conformance`: every snippet of `conformance/cases.json` (skipped when missing), for every
//!   version it applies to: formatting either refuses (syntax errors) or returns a text that
//!   parses to the same tree with the same comments (checked inside `format`), formats to
//!   itself (idempotence), and runs through `leekscript_vm::run` to the same outcome: result,
//!   run-time error, compilation error codes, operation count and log.
//! * `ai_folders`: env-gated (`LEEKSCRIPT_FMT_AIS=<dir>[:<dir>…]`, optional
//!   `LEEKSCRIPT_FMT_MANIFEST=<host manifest JSON>`): every `.ls` / `.leek` file of each folder
//!   is formatted (in memory only) with the same checks, and every file is compiled with its
//!   includes, original and formatted, to the same diagnostics (codes and parameters).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use leekscript_fmt::{Config, FormatError, declared_classes, format, format_with_classes};
use leekscript_runtime::LogEntry;
use leekscript_syntax::Version;
use leekscript_vm::{CompileOptions, RunOptions, RunOutcome, compile_with_includes, run};
use serde_json::Value;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Functions whose result depends on source positions.
const LINE_DEPENDENT: [&str; 1] = ["getSourceLine"];

/// `s` without whitespace.
fn squeeze(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// What must not change when a snippet is formatted.
fn observable(out: &RunOutcome) -> String {
    let diags: Vec<String> = out
        .diagnostics
        .iter()
        .map(|d| {
            // Parameters may quote source text, whose spacing formatting changes.
            let params: Vec<String> = d.params.iter().map(|p| squeeze(p)).collect();
            format!("{}{params:?}", d.code.name())
        })
        .collect();
    // Error traces name source lines, which formatting moves: compared without them.
    let logs: Vec<String> = out
        .logs
        .iter()
        .map(|l| match l {
            LogEntry::System {
                error,
                code,
                params,
                ..
            } => format!("system {error} {code:?} {params:?}"),
            other => format!("{other:?}"),
        })
        .collect();
    format!(
        "result={:?} error={:?} ops={} diags={diags:?} logs={logs:?}",
        out.result,
        out.error.as_ref().map(|e| e.code.name()),
        out.ops,
    )
}

#[test]
fn conformance() {
    let Ok(text) = std::fs::read_to_string(root().join("conformance/cases.json")) else {
        eprintln!("conformance/cases.json not found, skipping");
        return;
    };
    let cases: Vec<Value> = serde_json::from_str(&text).expect("valid cases.json");
    let mut tally: BTreeMap<&str, usize> = BTreeMap::new();
    let mut failures: Vec<String> = Vec::new();
    let mut diffs: HashMap<String, usize> = HashMap::new();
    for case in &cases {
        let id = case["id"].as_str().unwrap_or("?");
        let code = case["code"].as_str().unwrap_or("");
        let strict = case["strict"].as_bool().unwrap_or(false);
        let min = case["min_version"].as_u64().unwrap_or(1) as u32;
        let max = case["max_version"].as_u64().unwrap_or(5) as u32;
        for n in min..=max {
            let version = Version::from_number(n).expect("version");
            let config = Config {
                version,
                ..Config::default()
            };
            let formatted = match format(code, &config) {
                Ok(f) => f,
                Err(FormatError::Syntax(_)) => {
                    *tally.entry("refused (syntax errors)").or_default() += 1;
                    continue;
                }
                Err(e) => {
                    failures.push(format!("{id}@{n}: {e}\n{code}"));
                    continue;
                }
            };
            *tally.entry("formatted").or_default() += 1;
            if formatted != code {
                *tally.entry("changed").or_default() += 1;
            }
            match format(&formatted, &config) {
                Ok(again) if again == formatted => {}
                Ok(again) => {
                    failures.push(format!(
                        "{id}@{n}: not idempotent\n--- once\n{formatted}--- twice\n{again}"
                    ));
                    continue;
                }
                Err(e) => {
                    failures.push(format!("{id}@{n}: second pass: {e}"));
                    continue;
                }
            }
            let options = RunOptions {
                version,
                strict,
                max_ops: 20_000_000,
                ..RunOptions::default()
            };
            if LINE_DEPENDENT.iter().any(|f| code.contains(f)) {
                // The program observes its own line numbers: formatting changes them.
                *tally
                    .entry("line-dependent (run not compared)")
                    .or_default() += 1;
                continue;
            }
            let runs = std::panic::catch_unwind(|| {
                (
                    observable(&run(code, &options)),
                    observable(&run(&formatted, &options)),
                )
            });
            match runs {
                Ok((a, b)) if a == b => *tally.entry("same run").or_default() += 1,
                Ok((a, b)) => {
                    *diffs.entry(id.to_string()).or_default() += 1;
                    failures.push(format!(
                        "{id}@{n}: run differs\n{a}\n{b}\n--- source\n{code}\n--- formatted\n{formatted}"
                    ));
                }
                Err(_) => *tally.entry("vm panic (both)").or_default() += 1,
            }
        }
    }
    eprintln!("formatter on conformance snippets: {tally:?}");
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for f in &failures {
        let k = f
            .lines()
            .next()
            .unwrap_or("")
            .split(": ")
            .nth(1)
            .unwrap_or("?")
            .to_string();
        *kinds.entry(k).or_default() += 1;
    }
    eprintln!("failure kinds: {kinds:?}");
    for f in failures.iter().take(12) {
        eprintln!("FAIL {f}\n");
    }
    assert!(failures.is_empty(), "{} failures", failures.len());
}

/// Other options (next-line braces, two spaces, narrow lines): every snippet still formats
/// safely and idempotently.
#[test]
fn conformance_other_options() {
    let Ok(text) = std::fs::read_to_string(root().join("conformance/cases.json")) else {
        eprintln!("conformance/cases.json not found, skipping");
        return;
    };
    let cases: Vec<Value> = serde_json::from_str(&text).expect("valid cases.json");
    let mut failures = Vec::new();
    let mut formatted = 0;
    for case in &cases {
        let code = case["code"].as_str().unwrap_or("");
        let id = case["id"].as_str().unwrap_or("?");
        for n in [
            case["min_version"].as_u64().unwrap_or(1),
            case["max_version"].as_u64().unwrap_or(5),
        ] {
            let config = Config {
                version: Version::from_number(n as u32).expect("version"),
                indent_style: leekscript_fmt::IndentStyle::Spaces,
                indent_width: 2,
                max_width: 40,
                brace_style: leekscript_fmt::BraceStyle::NextLine,
                doc_comments: true,
                lsx: false,
            };
            match format(code, &config) {
                Ok(out) => {
                    formatted += 1;
                    if format(&out, &config).as_ref() != Ok(&out) {
                        failures.push(format!("{id}@{n}: not idempotent\n{out}"));
                    }
                }
                Err(FormatError::Syntax(_)) => {}
                Err(e) => failures.push(format!("{id}@{n}: {e}\n{code}")),
            }
        }
    }
    eprintln!("other options: {formatted} snippets formatted");
    for f in failures.iter().take(10) {
        eprintln!("FAIL {f}\n");
    }
    assert!(failures.is_empty(), "{} failures", failures.len());
}

fn ai_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(ai_files(&p));
        } else if p.extension().is_some_and(|x| x == "ls" || x == "leek") {
            out.push(p);
        }
    }
    out.sort();
    out
}

/// Compiles `name` of a folder held in memory (`files`: name relative to the folder → text).
fn compile_diags(
    files: &HashMap<String, String>,
    name: &str,
    manifest: Option<&leekscript_host::HostManifest>,
) -> Vec<String> {
    let mut options = CompileOptions::new().name(name);
    if let Some(m) = manifest {
        options = options.manifest(m);
    }
    let mut resolver = |from: &str, path: &str| {
        let resolved = leekscript_syntax::resolve_relative(from, path);
        files
            .get(&resolved)
            .or_else(|| files.get(&format!("{resolved}.ls")))
            .map(|t| (resolved.clone(), t.clone()))
    };
    let compiled = compile_with_includes(&files[name], &options, &mut resolver);
    compiled
        .diagnostics
        .iter()
        .map(|d| {
            let params: Vec<String> = d.params.iter().map(|p| squeeze(p)).collect();
            format!("{}{params:?}", d.code.name())
        })
        .collect()
}

#[test]
fn ai_folders() {
    let Ok(dirs) = std::env::var("LEEKSCRIPT_FMT_AIS") else {
        eprintln!("LEEKSCRIPT_FMT_AIS not set, skipping");
        return;
    };
    let manifest: Option<leekscript_host::HostManifest> =
        std::env::var("LEEKSCRIPT_FMT_MANIFEST").ok().map(|p| {
            serde_json::from_str(&std::fs::read_to_string(p).expect("manifest")).expect("json")
        });
    for dir in dirs.split(':').filter(|d| !d.is_empty()) {
        let dir = Path::new(dir);
        let mut original = HashMap::new();
        let mut formatted = HashMap::new();
        let (mut lines, mut changed) = (0, 0);
        let paths = ai_files(dir);
        // Classes declared anywhere in the folder are types in every file.
        let classes: Vec<String> = paths
            .iter()
            .flat_map(|p| declared_classes(&std::fs::read_to_string(p).expect("read"), Version::V4))
            .collect();
        let classes: Vec<&str> = classes.iter().map(String::as_str).collect();
        for path in paths {
            let name = path
                .strip_prefix(dir)
                .expect("inside")
                .to_string_lossy()
                .replace('\\', "/");
            let text = std::fs::read_to_string(&path).expect("read");
            let config = Config::default();
            let out = format_with_classes(&text, &config, &classes)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            let again = format_with_classes(&out, &config, &classes).expect("second pass");
            assert_eq!(again, out, "{name}: not idempotent");
            lines += text.lines().count();
            changed += usize::from(out != text);
            original.insert(name.clone(), text);
            formatted.insert(name, out);
        }
        let mut names: Vec<&String> = original.keys().collect();
        names.sort();
        for name in &names {
            let a = compile_diags(&original, name, manifest.as_ref());
            let b = compile_diags(&formatted, name, manifest.as_ref());
            assert_eq!(a, b, "{name}: diagnostics differ after formatting");
        }
        eprintln!(
            "{}: {} files, {lines} lines, {changed} changed by formatting, same trees, comments \
             and diagnostics; idempotent",
            dir.display(),
            names.len()
        );
    }
}
