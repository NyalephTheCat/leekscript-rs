//! Compiling programs into a plugin: code generation into an object file, the payload, and
//! the link into a shared library.

use std::hash::Hasher;
use std::path::{Path, PathBuf};
use std::process::Command;

use leekscript_host::ManifestHash;
use leekscript_jit::aot::{Fnv64, ObjectCompiler, ProgramCode, Ref, helper_count};
use leekscript_jit::{Coverage, aot};
use leekscript_syntax::Version;
use leekscript_vm::Compiled;
use leekscript_vm::ir::Program;

use crate::abi::{self, Header};
use crate::codec::Writer;
use crate::error::AotError;

/// A program to put in a plugin.
#[derive(Debug, Clone, Copy)]
pub struct PluginProgram<'a> {
    /// Its name (the entry file, for messages).
    pub name: &'a str,
    /// The lowered program.
    pub program: &'a Program,
    /// The language version it was compiled for.
    pub version: Version,
    /// Strict mode.
    pub strict: bool,
    /// Hash of the manifest it was compiled against (`None`: no host).
    pub manifest_hash: Option<ManifestHash>,
}

impl<'a> PluginProgram<'a> {
    /// A compiled program (`None` when it did not compile).
    pub fn from_compiled(name: &'a str, compiled: &'a Compiled) -> Option<PluginProgram<'a>> {
        Some(PluginProgram {
            name,
            program: compiled.program.as_deref()?,
            version: compiled.version,
            strict: compiled.strict,
            manifest_hash: compiled.manifest_hash,
        })
    }
}

/// How to link plugins.
#[derive(Debug, Clone, Default)]
pub struct BuildOptions {
    /// The linker driver (default: `$LEEKSCRIPT_AOT_CC`, else `$CC`, else `cc`; `link.exe`
    /// on Windows).
    pub linker: Option<PathBuf>,
}

/// What [`build`] produced.
#[derive(Debug, Clone, Default)]
pub struct BuildReport {
    /// Function bodies compiled to native code (all programs).
    pub compiled_functions: usize,
    /// Function bodies (all programs).
    pub functions: usize,
    /// How the IR nodes are executed.
    pub coverage: Coverage,
    /// Size of the payload in bytes.
    pub payload_size: usize,
}

/// The object file of a plugin holding `programs`, and its report.
pub fn object(programs: &[PluginProgram<'_>]) -> Result<(Vec<u8>, BuildReport), AotError> {
    let mut oc = ObjectCompiler::new("lsai")?;
    let mut report = BuildReport::default();
    let mut w = Writer::default();
    w.str(&oc.target());
    let features = oc.isa_features();
    w.us(features.len());
    for f in &features {
        w.str(f);
    }
    w.us(programs.len());
    for (pi, p) in programs.iter().enumerate() {
        let prefix = abi::body_symbol(pi, 0);
        let prefix = &prefix[..prefix.len() - 1];
        let code = oc.add_program(p.program, p.version.number(), prefix)?;
        report.functions += code.bodies.len();
        report.compiled_functions += code.bodies.iter().flatten().count();
        add_coverage(&mut report.coverage, &code.coverage);
        program_entry(&mut w, p, &code)?;
    }
    let payload = w.buf;
    report.payload_size = payload.len();
    let mut h = Fnv64::default();
    h.write(&payload);
    let header = Header {
        magic: abi::MAGIC,
        abi_version: abi::ABI_VERSION,
        header_size: Header::SIZE as u32,
        toolchain: Header::toolchain_field(),
        helper_count: helper_count() as u32,
        program_count: programs.len() as u32,
        helper_fingerprint: aot::helper_fingerprint(),
        payload_size: payload.len() as u64,
        payload_checksum: h.finish(),
    };
    oc.add_data(abi::HEADER_SYMBOL, header.to_bytes().to_vec(), 8)?;
    oc.add_data(abi::PAYLOAD_SYMBOL, payload, 8)?;
    Ok((oc.finish()?, report))
}

fn add_coverage(a: &mut Coverage, b: &Coverage) {
    a.native += b.native;
    a.helper += b.helper;
    a.interpreted += b.interpreted;
}

/// One program of the payload.
fn program_entry(
    w: &mut Writer,
    p: &PluginProgram<'_>,
    code: &ProgramCode,
) -> Result<(), AotError> {
    w.str(p.name);
    w.u32(p.version.number());
    w.bool(p.strict);
    match p.manifest_hash {
        None => w.u8(0),
        Some(h) => {
            w.u8(1);
            w.buf.extend_from_slice(&h.0.to_le_bytes());
        }
    }
    // Each program has its own sharing tables: nothing is shared between programs.
    let ir = crate::codec::encode(p.program).map_err(AotError::Encode)?;
    w.bytes(&ir);
    w.us(code.bodies.len());
    for b in &code.bodies {
        match b {
            None => w.u8(0),
            Some(b) => {
                w.u8(1);
                w.u32(b.temps);
                w.u32(b.iters);
                w.us(b.dyn_slots.len());
                for &(s, t) in &b.dyn_slots {
                    w.us(s);
                    w.u32(t);
                }
                w.us(b.params.len());
                for &(s, t) in &b.params {
                    w.us(s);
                    w.u32(t);
                }
                w.us(b.frame_slots);
            }
        }
    }
    w.us(code.refs.len());
    for r in &code.refs {
        match r {
            Ref::Node(kind, ordinal) => {
                w.u8(kind.code());
                w.u32(*ordinal);
            }
            Ref::Cache => w.u8(CACHE_REF),
        }
    }
    Ok(())
}

/// The code of a [`Ref::Cache`] in the payload.
pub(crate) const CACHE_REF: u8 = 255;

/// Compiles `programs` into the plugin `out` (a shared library: `.so`, `.dylib`, `.dll`).
pub fn build(
    programs: &[PluginProgram<'_>],
    out: &Path,
    options: &BuildOptions,
) -> Result<BuildReport, AotError> {
    let (obj, report) = object(programs)?;
    link(&obj, out, options)?;
    Ok(report)
}

/// A path next to `out` for a temporary file.
fn sibling(out: &Path, suffix: &str) -> PathBuf {
    let mut name = out.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}{suffix}", std::process::id()));
    out.with_file_name(name)
}

/// Links an object file into the shared library `out` (written to a temporary file next to
/// it, then renamed: a reader never sees a partial library).
pub fn link(object: &[u8], out: &Path, options: &BuildOptions) -> Result<(), AotError> {
    let obj_path = sibling(out, ".o");
    let tmp_out = sibling(out, ".tmp");
    std::fs::write(&obj_path, object).map_err(|e| AotError::io(&obj_path, e))?;
    let result = run_linker(&obj_path, &tmp_out, options)
        .and_then(|()| std::fs::rename(&tmp_out, out).map_err(|e| AotError::io(out, e)));
    let _ = std::fs::remove_file(&obj_path);
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp_out);
    }
    result
}

fn linker(options: &BuildOptions) -> PathBuf {
    if let Some(l) = &options.linker {
        return l.clone();
    }
    for var in ["LEEKSCRIPT_AOT_CC", "CC"] {
        if let Some(v) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            return PathBuf::from(v);
        }
    }
    PathBuf::from(if cfg!(windows) { "link.exe" } else { "cc" })
}

fn run_linker(obj: &Path, out: &Path, options: &BuildOptions) -> Result<(), AotError> {
    let program = linker(options);
    let mut cmd = Command::new(&program);
    if cfg!(target_os = "windows") {
        // MSVC `link.exe`; the exports are the plugin's symbols (untested platform).
        cmd.arg("/NOLOGO")
            .arg("/DLL")
            .arg("/NOENTRY")
            .arg("/NODEFAULTLIB")
            .arg(format!("/OUT:{}", out.display()))
            .arg(obj);
        for s in exported_symbols(obj)? {
            let data = s == abi::HEADER_SYMBOL || s == abi::PAYLOAD_SYMBOL;
            cmd.arg(format!("/EXPORT:{s}{}", if data { ",DATA" } else { "" }));
        }
    } else if cfg!(target_vendor = "apple") {
        cmd.arg("-dynamiclib")
            .arg("-nostdlib")
            .arg("-o")
            .arg(out)
            .arg(obj);
    } else {
        // No C runtime, no libraries: the plugin imports nothing (`-z defs` turns any
        // undefined symbol, such as an unexpected library call, into an error).
        cmd.arg("-shared")
            .arg("-nostdlib")
            .arg("-Wl,-z,defs")
            .arg("-o")
            .arg(out)
            .arg(obj);
    }
    let output = cmd.output().map_err(|e| AotError::Link {
        linker: program.display().to_string(),
        message: e.to_string(),
    })?;
    if !output.status.success() {
        return Err(AotError::Link {
            linker: program.display().to_string(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok(())
}

/// The global symbols an object file defines (the plugin's exports, for linkers that need
/// them listed).
fn exported_symbols(obj: &Path) -> Result<Vec<String>, AotError> {
    use object::{Object, ObjectSymbol};
    let data = std::fs::read(obj).map_err(|e| AotError::io(obj, e))?;
    let file = object::File::parse(&*data).map_err(|e| AotError::Link {
        linker: "object".into(),
        message: e.to_string(),
    })?;
    Ok(file
        .symbols()
        .filter(|s| s.is_global() && s.is_definition())
        .filter_map(|s| s.name().ok().map(str::to_owned))
        .collect())
}
