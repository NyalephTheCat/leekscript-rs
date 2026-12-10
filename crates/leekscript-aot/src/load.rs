//! Loading plugins: the file is checked first (header, versions, payload, target, manifest)
//! without executing anything, then opened with the dynamic loader and exposed as
//! [`Backend`]s.

use std::hash::Hasher;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use leekscript_host::ManifestHash;
use leekscript_jit::aot::{self, AotEntry, Fnv64, NodeKind, NodeTable};
use leekscript_jit::{FieldCache, NativeCtx};
use leekscript_runtime::RuntimeError;
use leekscript_syntax::Version;
use leekscript_vm::ir::{FuncIdx, Program};
use leekscript_vm::{Ai, AiOptions, Backend, Body, BodyLayout, Exit};

use crate::abi::{self, Header};
use crate::build::CACHE_REF;
use crate::codec::Reader;
use crate::error::AotError;

/// A loaded plugin: its programs.
pub struct Plugin {
    path: PathBuf,
    programs: Vec<LoadedProgram>,
}

impl std::fmt::Debug for Plugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plugin")
            .field("path", &self.path)
            .field("programs", &self.programs)
            .finish()
    }
}

/// A program of a loaded plugin.
pub struct LoadedProgram {
    name: String,
    version: Version,
    strict: bool,
    manifest_hash: Option<ManifestHash>,
    program: Rc<Program>,
    backend: Rc<PluginBackend>,
}

impl std::fmt::Debug for LoadedProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedProgram")
            .field("name", &self.name)
            .field("version", &self.version)
            .field("strict", &self.strict)
            .field("manifest_hash", &self.manifest_hash)
            .field("functions", &self.program.funcs.len())
            .field("compiled", &self.compiled_functions())
            .finish()
    }
}

impl LoadedProgram {
    /// Its name (the entry file it was compiled from).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The language version it was compiled for.
    pub fn version(&self) -> Version {
        self.version
    }

    /// Strict mode.
    pub fn strict(&self) -> bool {
        self.strict
    }

    /// Hash of the manifest it was compiled against.
    pub fn manifest_hash(&self) -> Option<ManifestHash> {
        self.manifest_hash
    }

    /// The lowered program (decoded from the plugin).
    pub fn program(&self) -> &Rc<Program> {
        &self.program
    }

    /// Number of function bodies compiled to native code.
    pub fn compiled_functions(&self) -> usize {
        self.backend.bodies.iter().flatten().count()
    }

    /// The backend running its compiled bodies (`None` when none is compiled: a version 1
    /// program is interpreted).
    pub fn backend(&self) -> Option<Rc<dyn Backend>> {
        (self.compiled_functions() > 0).then(|| self.backend.clone() as Rc<dyn Backend>)
    }

    /// A new AI instance of the program, running the plugin's code.
    pub fn ai(&self, options: &AiOptions) -> Ai {
        let mut ai = Ai::from_program(
            self.program.clone(),
            self.version,
            self.strict,
            self.manifest_hash,
            options,
        );
        ai.set_backend(self.backend());
        ai
    }
}

/// The native code of a loaded program.
struct PluginBackend {
    bodies: Vec<Option<LoadedBody>>,
    /// Helpers, then the program references (node addresses into `program`, caches).
    table: Box<[usize]>,
    /// Inline caches the table points to.
    #[allow(clippy::vec_box)]
    _caches: Vec<Box<FieldCache>>,
    /// The program the table points into.
    _program: Rc<Program>,
    /// The library the bodies live in (unloaded when the last backend is dropped).
    _library: Rc<libloading::Library>,
}

struct LoadedBody {
    entry: AotEntry,
    layout: BodyLayout,
}

impl Backend for PluginBackend {
    fn layout(&self, func: FuncIdx) -> Option<&BodyLayout> {
        match self.bodies.get(func) {
            Some(Some(b)) => Some(&b.layout),
            _ => None,
        }
    }

    fn run(&self, func: FuncIdx, body: &mut Body<'_, '_, '_>) -> Result<Exit, RuntimeError> {
        let Some(Some(f)) = self.bodies.get(func) else {
            return Err(body.take_error());
        };
        let (counter, limit) = body.ops().raw_parts();
        let ctx = NativeCtx::of(body);
        let p = std::ptr::from_mut(body).cast::<u8>();
        // The entry's contract (asserted when it was resolved, `resolve`): `p` is the
        // exclusive body lent for the call, `counter` and `limit` the operation counter's
        // cells (alive for the run), `ctx` the body's context (on this stack frame, pointing
        // to its temporaries, reserved by the interpreter for `f.layout`, and its `this`),
        // `table` this program's table (owned by `self`).
        let code = (f.entry)(p, counter, limit, &raw const ctx, self.table.as_ptr());
        match code {
            0 => Ok(Exit::End),
            3 => Ok(Exit::Return),
            _ => Err(body.take_error()),
        }
    }
}

/// A program's entry of the payload.
struct ProgramEntry {
    name: String,
    version: Version,
    strict: bool,
    manifest_hash: Option<ManifestHash>,
    program: Program,
    bodies: Vec<Option<BodyEntry>>,
    refs: Vec<Option<(NodeKind, u32)>>,
}

/// A compiled body's layout in the payload.
struct BodyEntry {
    temps: u32,
    iters: u32,
    dyn_slots: Vec<(usize, u32)>,
    params: Vec<(usize, u32)>,
    frame_slots: usize,
}

/// What the file says, checked.
struct Checked {
    header: Header,
    programs: Vec<ProgramEntry>,
}

/// The data of an exported symbol of a shared library file.
fn symbol_data<'d>(
    file: &object::File<'d>,
    name: &str,
    size: u64,
) -> Result<Option<&'d [u8]>, AotError> {
    use object::{Object, ObjectSection};
    let corrupt = |e: object::Error| AotError::NotAPlugin(e.to_string());
    let exports = file.exports().map_err(corrupt)?;
    let Some(address) = exports.iter().find_map(|e| {
        let n = e.name();
        // Mach-O symbols carry a leading underscore.
        (n == name.as_bytes() || n.strip_prefix(b"_") == Some(name.as_bytes()))
            .then_some(e.address())
    }) else {
        return Ok(None);
    };
    for s in file.sections() {
        if (s.address()..s.address().saturating_add(s.size())).contains(&address) {
            return match s.data_range(address, size).map_err(corrupt)? {
                Some(d) => Ok(Some(d)),
                None => Err(AotError::NotAPlugin(format!("symbol {name} is truncated"))),
            };
        }
    }
    Err(AotError::NotAPlugin(format!(
        "symbol {name} is not in a section"
    )))
}

/// Checks a plugin file without loading it: format, header, versions, helpers, payload
/// checksum and decoding, target and CPU features.
fn check_file(data: &[u8]) -> Result<Checked, AotError> {
    let file = object::File::parse(data).map_err(|e| AotError::NotAPlugin(e.to_string()))?;
    let Some(hb) = symbol_data(&file, abi::HEADER_SYMBOL, Header::SIZE as u64)? else {
        return Err(AotError::NotAPlugin(format!(
            "no {} symbol",
            abi::HEADER_SYMBOL
        )));
    };
    let header =
        Header::from_bytes(hb).ok_or_else(|| AotError::NotAPlugin("truncated header".into()))?;
    if header.magic != abi::MAGIC {
        return Err(AotError::NotAPlugin("bad magic".into()));
    }
    if header.abi_version != abi::ABI_VERSION {
        return Err(AotError::AbiVersion {
            found: header.abi_version,
            expected: abi::ABI_VERSION,
        });
    }
    if header.header_size as usize != Header::SIZE {
        return Err(AotError::Corrupt(format!(
            "header size {}",
            header.header_size
        )));
    }
    if header.toolchain != Header::toolchain_field() {
        return Err(AotError::Toolchain {
            found: header.toolchain_name(),
            expected: abi::TOOLCHAIN.to_owned(),
        });
    }
    if header.helper_count as usize != aot::helper_count()
        || header.helper_fingerprint != aot::helper_fingerprint()
    {
        return Err(AotError::Helpers);
    }
    let Some(payload) = symbol_data(&file, abi::PAYLOAD_SYMBOL, header.payload_size)? else {
        return Err(AotError::NotAPlugin(format!(
            "no {} symbol",
            abi::PAYLOAD_SYMBOL
        )));
    };
    let mut h = Fnv64::default();
    h.write(payload);
    if h.finish() != header.payload_checksum {
        return Err(AotError::Corrupt("payload checksum mismatch".into()));
    }
    let corrupt = |e: crate::codec::CodecError| AotError::Corrupt(e.0);
    let mut r = Reader::new(payload);
    let target = r.str().map_err(corrupt)?;
    let host = aot::host_target()?;
    if target != host {
        return Err(AotError::Target {
            found: target,
            expected: host,
        });
    }
    let n = r.len().map_err(corrupt)?;
    let mut features = Vec::with_capacity(n);
    for _ in 0..n {
        features.push(r.str().map_err(corrupt)?);
    }
    let host_features = aot::host_isa_features()?;
    let missing: Vec<String> = features
        .into_iter()
        .filter(|f| !host_features.contains(f))
        .collect();
    if !missing.is_empty() {
        return Err(AotError::Features(missing));
    }
    let n = r.len().map_err(corrupt)?;
    if n != header.program_count as usize {
        return Err(AotError::Corrupt("program count".into()));
    }
    let mut programs = Vec::with_capacity(n);
    for _ in 0..n {
        programs.push(program_entry(&mut r).map_err(corrupt)?);
    }
    if !r.at_end() {
        return Err(AotError::Corrupt("trailing bytes".into()));
    }
    Ok(Checked { header, programs })
}

fn program_entry(r: &mut Reader<'_>) -> Result<ProgramEntry, crate::codec::CodecError> {
    let bad = |w: &str| crate::codec::CodecError(format!("malformed payload: {w}"));
    let name = r.str()?;
    let version = Version::from_number(r.u32()?).ok_or_else(|| bad("version"))?;
    let strict = r.bool()?;
    let manifest_hash = match r.u8()? {
        0 => None,
        1 => {
            let mut a = [0u8; 16];
            for b in &mut a {
                *b = r.u8()?;
            }
            Some(ManifestHash(u128::from_le_bytes(a)))
        }
        _ => return Err(bad("manifest hash")),
    };
    let program = crate::codec::decode(r.bytes()?)?;
    let n = r.len()?;
    if n != program.funcs.len() {
        return Err(bad("body count"));
    }
    let mut bodies = Vec::with_capacity(n);
    for _ in 0..n {
        bodies.push(if r.bool()? {
            let temps = r.u32()?;
            let iters = r.u32()?;
            let k = r.len()?;
            let mut dyn_slots = Vec::with_capacity(k);
            for _ in 0..k {
                dyn_slots.push((r.us()?, r.u32()?));
            }
            let k = r.len()?;
            let mut params = Vec::with_capacity(k);
            for _ in 0..k {
                params.push((r.us()?, r.u32()?));
            }
            let frame_slots = r.us()?;
            Some(BodyEntry {
                temps,
                iters,
                dyn_slots,
                params,
                frame_slots,
            })
        } else {
            None
        });
    }
    let n = r.len()?;
    let mut refs = Vec::with_capacity(n);
    for _ in 0..n {
        let code = r.u8()?;
        refs.push(if code == CACHE_REF {
            None
        } else {
            let kind = NodeKind::from_code(code).ok_or_else(|| bad("reference"))?;
            Some((kind, r.u32()?))
        });
    }
    Ok(ProgramEntry {
        name,
        version,
        strict,
        manifest_hash,
        program,
        bodies,
        refs,
    })
}

impl Plugin {
    /// Checks and loads the plugin at `path` for a host whose manifest has hash
    /// `manifest_hash` (`None`: no host functions): every program must have been compiled
    /// against that manifest.
    ///
    /// Everything is checked in the file before it is handed to the dynamic loader: a file
    /// that is not a plugin, a plugin of another ABI or toolchain version, of another
    /// target, using CPU features the host lacks, damaged or compiled against another
    /// manifest is refused with an error and nothing of it runs. A plugin is native code:
    /// only load plugins you built.
    pub fn open(path: &Path, manifest_hash: Option<ManifestHash>) -> Result<Plugin, AotError> {
        let data = std::fs::read(path).map_err(|e| AotError::io(path, e))?;
        let checked = check_file(&data)?;
        for p in &checked.programs {
            if p.manifest_hash != manifest_hash {
                return Err(AotError::Manifest {
                    program: p.name.clone(),
                    found: p.manifest_hash.map(|h| h.to_string()),
                    expected: manifest_hash.map(|h| h.to_string()),
                });
            }
        }
        let library = Rc::new(open_library(path)?);
        check_loaded_header(&library, &checked.header)?;
        let mut programs = Vec::with_capacity(checked.programs.len());
        for (pi, entry) in checked.programs.into_iter().enumerate() {
            programs.push(load_program(&library, pi, entry)?);
        }
        Ok(Plugin {
            path: path.to_path_buf(),
            programs,
        })
    }

    /// Checks a plugin file without loading it; returns its programs' names, versions,
    /// strict flags and manifest hashes.
    pub fn inspect(path: &Path) -> Result<Vec<ProgramInfo>, AotError> {
        let data = std::fs::read(path).map_err(|e| AotError::io(path, e))?;
        let checked = check_file(&data)?;
        Ok(checked
            .programs
            .iter()
            .map(|p| ProgramInfo {
                name: p.name.clone(),
                version: p.version,
                strict: p.strict,
                manifest_hash: p.manifest_hash,
                functions: p.program.funcs.len(),
                compiled_functions: p.bodies.iter().flatten().count(),
            })
            .collect())
    }

    /// The file it was loaded from.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Its programs.
    pub fn programs(&self) -> &[LoadedProgram] {
        &self.programs
    }

    /// Its first program (a plugin compiled from one AI has exactly one).
    pub fn program(&self) -> Option<&LoadedProgram> {
        self.programs.first()
    }
}

/// What [`Plugin::inspect`] reports of a program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramInfo {
    /// Its name.
    pub name: String,
    /// The language version.
    pub version: Version,
    /// Strict mode.
    pub strict: bool,
    /// The manifest hash.
    pub manifest_hash: Option<ManifestHash>,
    /// Number of functions.
    pub functions: usize,
    /// Number of functions compiled to native code.
    pub compiled_functions: usize,
}

#[allow(unsafe_code)]
fn open_library(path: &Path) -> Result<libloading::Library, AotError> {
    // SAFETY: loading a library runs its initialisers. The file was checked just before
    // (`check_file`): it is a plugin written by this toolchain's `build`, linked without
    // any C runtime or library (`-nostdlib`), so it has no initialiser and imports nothing.
    // A plugin is trusted native code (documented on `Plugin::open`).
    unsafe { libloading::Library::new(path) }.map_err(|e| AotError::Library(e.to_string()))
}

/// Checks that the library the loader mapped is the file that was checked (the loader
/// returns an already loaded library of the same name, which may be an older file).
#[allow(unsafe_code)]
fn check_loaded_header(library: &libloading::Library, header: &Header) -> Result<(), AotError> {
    let name = format!("{}\0", abi::HEADER_SYMBOL);
    // SAFETY: the symbol is looked up as a plain address (a data object), not called.
    let sym = unsafe { library.get::<*const u8>(name.as_bytes()) }
        .map_err(|e| AotError::Library(e.to_string()))?;
    let p: *const u8 = *sym;
    if p.is_null() {
        return Err(AotError::Changed);
    }
    // SAFETY: `lsai_header` is a read-only data object of `Header::SIZE` bytes in every
    // library this toolchain builds (checked in the file for the one at this path); it is
    // mapped as long as `library` is loaded, and only read here.
    let bytes = unsafe { std::slice::from_raw_parts(p, Header::SIZE) };
    if Header::from_bytes(bytes).as_ref() != Some(header) {
        return Err(AotError::Changed);
    }
    Ok(())
}

#[allow(unsafe_code)]
fn resolve(library: &libloading::Library, symbol: &str) -> Result<AotEntry, AotError> {
    let name = format!("{symbol}\0");
    // SAFETY: the symbols `lsai_body_<p>_<f>` of a plugin are functions the code generator
    // compiled with the `AotEntry` signature (`leekscript_jit::aot`), for this toolchain's
    // helper table (checked). They are called by `PluginBackend::run` only, with: the
    // exclusive `Body` of the running call (handed back to the helpers unchanged), the
    // operation counter's cells, the body's `NativeCtx` (its reserved temporaries and
    // `this`, read and written in place with the layout the helper fingerprint covers),
    // and the table built for this very program (helpers of
    // this process, addresses of the nodes of the decoded program and of caches the
    // backend owns). The function pointer is used only while the backend keeps `library`
    // loaded.
    let sym = unsafe { library.get::<AotEntry>(name.as_bytes()) }
        .map_err(|e| AotError::Library(e.to_string()))?;
    Ok(*sym)
}

fn load_program(
    library: &Rc<libloading::Library>,
    pi: usize,
    entry: ProgramEntry,
) -> Result<LoadedProgram, AotError> {
    let program = Rc::new(entry.program);
    let nodes = NodeTable::new(&program);
    let mut table = aot::helper_table();
    let mut caches = Vec::new();
    for r in &entry.refs {
        match r {
            Some((kind, ordinal)) => match nodes.get(*kind, *ordinal) {
                Some(a) => table.push(a),
                None => {
                    return Err(AotError::Corrupt(format!(
                        "reference to {kind:?} {ordinal} out of range"
                    )));
                }
            },
            None => {
                let c = Box::new(FieldCache::new());
                table.push(std::ptr::from_ref::<FieldCache>(&*c) as usize);
                caches.push(c);
            }
        }
    }
    let mut bodies = Vec::with_capacity(entry.bodies.len());
    for (fi, b) in entry.bodies.into_iter().enumerate() {
        bodies.push(match b {
            None => None,
            Some(BodyEntry {
                temps,
                iters,
                dyn_slots,
                params,
                frame_slots,
            }) => {
                let func = &program.funcs[fi];
                let slots = func.slots.max(1);
                let fits = |l: &[(usize, u32)]| l.iter().all(|&(s, t)| s < slots && t < temps);
                if !fits(&dyn_slots) || !fits(&params) || frame_slots > slots {
                    return Err(AotError::Corrupt(format!(
                        "body {fi}: a slot or temporary out of range"
                    )));
                }
                Some(LoadedBody {
                    entry: resolve(library, &abi::body_symbol(pi, fi))?,
                    layout: BodyLayout::new(func, temps, iters, &params, &dyn_slots, frame_slots),
                })
            }
        });
    }
    let backend = Rc::new(PluginBackend {
        bodies,
        table: table.into_boxed_slice(),
        _caches: caches,
        _program: program.clone(),
        _library: library.clone(),
    });
    Ok(LoadedProgram {
        name: entry.name,
        version: entry.version,
        strict: entry.strict,
        manifest_hash: entry.manifest_hash,
        program,
        backend,
    })
}
