//! `lsc lsx build`: compile an lsx program to LeekScript 4 and 5.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use leekscript_lsx::{CompileOptions, compile};
use leekscript_syntax::{Severity, Version};
use leekscript_vm::{CompileOptions as VmOptions, compile_with_includes};

use crate::files::Project;

/// Arguments of `lsc lsx build`.
pub struct BuildArgs {
    pub file: PathBuf,
    pub out_dir: Option<PathBuf>,
    pub targets: Vec<u32>,
    pub defines: Vec<String>,
    pub features: Vec<String>,
    pub manifest: Option<PathBuf>,
    pub warnings: bool,
    pub no_opt: bool,
    pub strict: bool,
    pub source: Option<u32>,
    pub profile: bool,
    pub no_comments: bool,
    pub split: bool,
}

/// Compiles, writes `<stem>.v<N>.leek` and `<stem>.v<N>.map.json` per target, then checks
/// each output as the game would (version, host manifest).
pub fn build(args: &BuildArgs) -> Result<ExitCode, String> {
    let project = Project::open(&args.file, args.manifest.as_deref())?;
    let name = project.name_of(&args.file)?;
    let text =
        std::fs::read_to_string(&args.file).map_err(|e| format!("{}: {e}", args.file.display()))?;
    let mut defines = BTreeMap::new();
    for d in &args.defines {
        let (k, v) = d
            .split_once('=')
            .ok_or_else(|| format!("--define {d}: expected NAME=VALUE"))?;
        defines.insert(k.to_string(), v.to_string());
    }
    let targets = if args.targets.is_empty() {
        vec![Version::V4, Version::V5]
    } else {
        args.targets
            .iter()
            .map(|n| Version::from_number(*n).ok_or(format!("unknown version {n}")))
            .collect::<Result<_, _>>()?
    };
    // `.lsx` files use the v5 grammar; other files are plain LeekScript 4 by default.
    let lsx_file = args.file.extension().is_some_and(|e| e == "lsx");
    let source = args
        .source
        .or(if lsx_file { None } else { Some(4) })
        .and_then(Version::from_number)
        .unwrap_or(Version::V5);
    let host_constants = host_constants(project.manifest.as_ref(), &targets);
    let options = CompileOptions {
        source,
        targets,
        defines,
        features: args.features.clone(),
        optimize: !args.no_opt,
        strict: args.strict,
        profile: args.profile,
        comments: !args.no_comments,
        split: args.split,
        host_constants,
    };
    let compiled = compile(
        &name,
        &text,
        &mut |from: &str, path: &str| project.resolve(from, path),
        &options,
    );
    if !compiled.errors.is_empty() {
        for e in &compiled.errors {
            eprintln!("error: {}", compiled.render(e));
        }
        return Ok(ExitCode::FAILURE);
    }
    let out_dir = args
        .out_dir
        .clone()
        .unwrap_or_else(|| args.file.parent().unwrap_or(Path::new(".")).join("build"));
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("{}: {e}", out_dir.display()))?;
    let stem = args
        .file
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("main");
    let mut failed = false;
    for out in &compiled.outputs {
        let n = out.version.number();
        let path = out_dir.join(format!("{stem}.v{n}.leek"));
        let map = out_dir.join(format!("{stem}.v{n}.map.json"));
        std::fs::write(&path, &out.text).map_err(|e| format!("{}: {e}", path.display()))?;
        std::fs::write(&map, compiled.source_map_json(out))
            .map_err(|e| format!("{}: {e}", map.display()))?;
        // A split output's modules, next to the main file.
        for part in &out.parts {
            let p = out_dir.join(&part.path);
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            std::fs::write(&p, &part.text).map_err(|e| format!("{}: {e}", p.display()))?;
            let m = p.with_extension("map.json");
            std::fs::write(&m, compiled.source_map_of(out.version, &part.lines))
                .map_err(|e| format!("{}: {e}", m.display()))?;
        }
        // The game's check: the output alone (with its modules' files), at its version, with
        // the host's functions.
        let file_name = format!("{stem}.v{n}.leek");
        let check = compile_with_includes(
            &out.text,
            &VmOptions {
                version: out.version,
                strict: args.strict,
                manifest: project.manifest.as_ref(),
                name: &file_name,
            },
            &mut |_: &str, path: &str| {
                out.parts
                    .iter()
                    .find(|p| p.path == path)
                    .map(|p| (p.path.clone(), p.text.clone()))
            },
        );
        let (mut errors, mut warnings) = (0, 0);
        for d in &check.diagnostics {
            let error = d.severity == Severity::Error;
            if error {
                errors += 1;
            } else {
                warnings += 1;
            }
            if error || args.warnings {
                let (_, pos) = check.locate(d);
                let origin = source_line(&compiled, out, pos.line.saturating_sub(1))
                    .map(|s| format!(" (from {s})"))
                    .unwrap_or_default();
                eprintln!(
                    "{}: {}:{}:{}: {}{origin}",
                    if error { "error" } else { "warning" },
                    path.display(),
                    pos.line,
                    pos.column + 1,
                    leekscript_ls::features::message(d)
                );
            }
        }
        failed |= errors > 0;
        // Java methods near the JVM's limit (Leek Wars refuses the AI beyond it).
        for m in out
            .methods
            .iter()
            .filter(|m| m.bytes >= leekscript_lsx::size::WARN)
        {
            let at = if m.span.is_empty() {
                String::new()
            } else {
                let loc = compiled.sources.locate(m.span.start as usize);
                format!(
                    " ({}:{})",
                    compiled.sources.files()[loc.file].name,
                    loc.pos.line
                )
            };
            eprintln!(
                "warning: {}: `{}`{at} is about {} bytes of Java bytecode, near the 65 535 limit \
                 (beyond it Leek Wars refuses the AI: CODE_TOO_LARGE); split it",
                path.display(),
                m.name,
                m.bytes
            );
        }
        if let Some(m) = out.methods.first() {
            println!(
                "{}: largest Java method `{}`, about {} bytes of {} ({}%)",
                path.display(),
                m.name,
                m.bytes,
                leekscript_lsx::size::LIMIT,
                m.bytes * 100 / leekscript_lsx::size::LIMIT
            );
        }
        let s = &out.stats;
        println!(
            "{} ({} lines, {errors} errors, {warnings} warnings; optimised: {} calls inlined, {} null tests, {} compound assignments, {} divisions, {} constructors, {} copies, {} cached reads, {} specialised functions, {} types declared, {} patterns, {} constants folded, {} shifts, {} switches, {} unused declarations removed, {} singletons, {} arrays split, {} tuple returns, {} temporaries forwarded, {} locals sunk or forwarded)",
            path.display(),
            out.text.lines().count()
                + out
                    .parts
                    .iter()
                    .map(|p| p.text.lines().count())
                    .sum::<usize>(),
            s.inlined,
            s.null_tests,
            s.compound,
            s.halvings,
            s.constructors,
            s.copies,
            s.hoisted,
            s.specialised,
            s.typed,
            s.patterns,
            s.folded,
            s.shifts,
            s.dispatched,
            s.shaken,
            s.singletons,
            s.scalars,
            s.tuples,
            s.forwarded,
            s.locals
        );
    }
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// `file:line` of the lsx source behind an output line (0-based): the statement starting at
/// or before it.
fn source_line(
    compiled: &leekscript_lsx::Compiled,
    out: &leekscript_lsx::Output,
    line: u32,
) -> Option<String> {
    let (_, file, src) = out.lines.iter().rev().find(|(o, _, _)| *o <= line)?;
    let name = &compiled.sources.files().get(*file as usize)?.name;
    Some(format!("{name}:{}", src + 1))
}

/// The manifest's constants available in every target version, as LeekScript literals.
fn host_constants(
    manifest: Option<&leekscript_host::HostManifest>,
    targets: &[Version],
) -> std::collections::BTreeMap<String, String> {
    use leekscript_host::ConstValue;
    let mut out = std::collections::BTreeMap::new();
    let Some(m) = manifest else {
        return out;
    };
    let numbers: Vec<u32> = targets.iter().map(|v| v.number()).collect();
    let (Some(&lo), Some(&hi)) = (numbers.iter().min(), numbers.iter().max()) else {
        return out;
    };
    for c in &m.constants {
        if u32::from(c.since) > lo || c.until.is_some_and(|u| u32::from(u) < hi) {
            continue;
        }
        let literal = match &c.value {
            ConstValue::Int(i) => i.to_string(),
            ConstValue::Real(r) if r.is_finite() => format!("{r:?}"),
            ConstValue::Real(_) => continue,
            ConstValue::String(s) => {
                format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
            }
        };
        out.insert(c.name.clone(), literal);
    }
    out
}
