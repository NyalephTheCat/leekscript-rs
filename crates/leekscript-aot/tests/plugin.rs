//! Building and loading plugins: a plugin runs like the interpreter, and anything that is
//! not a plugin for this host is refused cleanly.

use std::path::{Path, PathBuf};

use leekscript_aot::abi::{self, Header};
use leekscript_aot::{AotError, BuildOptions, Plugin, PluginProgram, build};
use leekscript_host::{FnId, HostFunction, HostManifest, HostType};
use leekscript_runtime::{RuntimeError, Value};
use leekscript_vm::{
    AiOptions, CompileOptions, Compiled, HostFunctions, HostVm, NoHost, RunOptions, compile,
    run_ai, run_hosted,
};

/// A fresh directory for a test.
fn dir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot-plugin")
        .join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("test directory");
    d
}

fn compiled(code: &str, options: &CompileOptions<'_>) -> Compiled {
    let c = compile(code, options);
    assert!(c.is_ok(), "{code}: {:?}", c.diagnostics);
    c
}

/// Builds a plugin of one program.
fn plugin_of(c: &Compiled, path: &Path) {
    let p = PluginProgram::from_compiled("main.leek", c).expect("compiled");
    build(&[p], path, &BuildOptions::default()).expect("build");
}

const PROGRAM: &str = r#"
class Point {
    integer x; integer y
    constructor(x, y) { this.x = x; this.y = y }
    integer norm1() { return abs(this.x) + abs(this.y) }
}
global total = 0
var pts = []
for (var i = 0; i < 50; i++) { push(pts, new Point(i, -i * 2)) }
var s = 0
for (var p in pts) { s += p.norm1() }
var m = ["a": 1, "b": 2.5]
var o = {k: "v" + s}
debug("sum " + s + " " + m["b"] + " " + o.k)
total += s
switch (s % 3) { case 0: s++ break; default: s-- }
return [s, total, sqrt(s), 10L ** 30, m, o]
"#;

#[test]
fn plugin_runs_like_the_interpreter() {
    let d = dir("runs");
    for version in [1, 2, 3, 4, 5] {
        let v = leekscript_syntax::Version::from_number(version).expect("version");
        let options = RunOptions {
            version: v,
            ..RunOptions::default()
        };
        let code = if version == 5 {
            PROGRAM
                .replace("abs(", "Math.abs(")
                .replace("push(pts, ", "pts.push(")
                .replace("sqrt(", "Math.sqrt(")
        } else if version == 4 {
            PROGRAM.to_owned()
        } else {
            // No big integers, classes with typed fields before v4.
            "var a = [1, 2, 3] var s = 0 for (var x in a) { s += x * 1.5 } debug(s) \
             var f = function(y) { return y + s } return [s, f(2), 'é' + s]"
                .to_owned()
        };
        let c = compiled(&code, &CompileOptions::new().version(v));
        let path = d.join(format!("v{version}.so"));
        plugin_of(&c, &path);
        let plugin = Plugin::open(&path, None).expect("load");
        let program = plugin.program().expect("one program");
        assert_eq!(program.version(), v);
        assert!(!program.strict());
        assert_eq!(program.compiled_functions() > 0, version >= 2);
        let ai = program.ai(&options.ai_options());
        let got = run_ai(ai, &options, &mut NoHost);
        let want = leekscript_vm::run(&code, &options);
        assert_eq!(format!("{:?}", got.result), format!("{:?}", want.result));
        assert_eq!(got.ops, want.ops, "v{version} operations");
        assert_eq!(got.ram, want.ram, "v{version} RAM");
        assert_eq!(format!("{:?}", got.logs), format!("{:?}", want.logs));
        assert_eq!(format!("{:?}", got.error), format!("{:?}", want.error));
    }
}

/// A host with one function.
struct Tick(i64);

impl HostFunctions for Tick {
    fn call(&mut self, _: FnId, args: &[Value], _: &mut dyn HostVm) -> Result<Value, RuntimeError> {
        self.0 += args.len() as i64 + 1;
        Ok(Value::Int(self.0))
    }
}

fn manifest(cost: i64) -> HostManifest {
    let mut m = HostManifest::new("test", "1");
    m.functions.push(
        HostFunction::new(FnId(7), "tick", HostType::Int)
            .param("x", HostType::Any)
            .cost(cost),
    );
    m
}

#[test]
fn hosted_plugin_and_persistent_globals() {
    let d = dir("hosted");
    let m = manifest(5);
    let code = "global n = 0 n += tick(n) var f = tick return [n, f(1)]";
    let c = compiled(code, &CompileOptions::new().manifest(&m));
    let path = d.join("ai.so");
    plugin_of(&c, &path);
    let plugin = Plugin::open(&path, Some(m.hash())).expect("load");
    let mut ai = plugin.program().expect("program").ai(&AiOptions::default());
    let mut reference = leekscript_vm::Ai::new(&c, &AiOptions::default()).expect("ai");
    let (mut h1, mut h2) = (Tick(0), Tick(0));
    for _ in 0..3 {
        let a = ai.run_turn(&mut h1, 100_000);
        let b = reference.run_turn(&mut h2, 100_000);
        assert_eq!(format!("{:?}", a.result), format!("{:?}", b.result));
        assert_eq!(a.ops, b.ops);
    }
    // The one-shot runner agrees too.
    let out = run_hosted(code, &RunOptions::default(), Some(&m), &mut Tick(0));
    assert!(out.error.is_none());
}

fn expect_err(r: Result<Plugin, AotError>) -> AotError {
    match r {
        Ok(_) => panic!("the plugin was accepted"),
        Err(e) => {
            // Every refusal explains itself.
            assert!(!e.to_string().is_empty());
            e
        }
    }
}

#[test]
fn wrong_manifest_is_refused() {
    let d = dir("manifest");
    let m = manifest(5);
    let c = compiled("return tick(1)", &CompileOptions::new().manifest(&m));
    let path = d.join("ai.so");
    plugin_of(&c, &path);
    let other = manifest(6);
    assert_ne!(m.hash(), other.hash());
    let e = expect_err(Plugin::open(&path, Some(other.hash())));
    assert!(matches!(e, AotError::Manifest { .. }), "{e}");
    let e = expect_err(Plugin::open(&path, None));
    assert!(matches!(e, AotError::Manifest { .. }), "{e}");
    // A program compiled without a host is refused by a host.
    let c = compiled("return 1", &CompileOptions::new());
    let path = d.join("nohost.so");
    plugin_of(&c, &path);
    let e = expect_err(Plugin::open(&path, Some(m.hash())));
    assert!(matches!(e, AotError::Manifest { .. }), "{e}");
    assert!(Plugin::open(&path, None).is_ok());
}

/// The offset of the header in a plugin file.
fn header_offset(bytes: &[u8]) -> usize {
    bytes
        .windows(8)
        .position(|w| w == abi::MAGIC)
        .expect("header in the file")
}

/// A copy of a valid plugin with its header changed by `patch`.
fn patched(src: &Path, dst: &Path, patch: impl Fn(&mut Header)) {
    let mut bytes = std::fs::read(src).expect("plugin");
    let at = header_offset(&bytes);
    let mut h = Header::from_bytes(&bytes[at..]).expect("header");
    patch(&mut h);
    bytes[at..at + Header::SIZE].copy_from_slice(&h.to_bytes());
    std::fs::write(dst, bytes).expect("write");
}

#[test]
fn mismatched_and_damaged_plugins_are_refused() {
    let d = dir("refused");
    let c = compiled(
        "var x = 1 for (var i = 0; i < 9; i++) { x *= 2 } return x",
        &CompileOptions::new(),
    );
    let good = d.join("good.so");
    plugin_of(&c, &good);
    assert!(Plugin::open(&good, None).is_ok());

    // ABI version.
    let p = d.join("abi.so");
    patched(&good, &p, |h| h.abi_version += 1);
    let e = expect_err(Plugin::open(&p, None));
    assert!(matches!(e, AotError::AbiVersion { .. }), "{e}");

    // Toolchain version.
    let p = d.join("toolchain.so");
    patched(&good, &p, |h| {
        h.toolchain = [0; 32];
        h.toolchain[..20].copy_from_slice(b"leekscript-aot 9.9.9");
    });
    let e = expect_err(Plugin::open(&p, None));
    assert!(matches!(e, AotError::Toolchain { .. }), "{e}");
    assert!(e.to_string().contains("9.9.9"));

    // Helper table.
    let p = d.join("helpers.so");
    patched(&good, &p, |h| h.helper_fingerprint ^= 1);
    let e = expect_err(Plugin::open(&p, None));
    assert!(matches!(e, AotError::Helpers), "{e}");

    // Payload checksum and size.
    let p = d.join("checksum.so");
    patched(&good, &p, |h| h.payload_checksum ^= 1);
    let e = expect_err(Plugin::open(&p, None));
    assert!(matches!(e, AotError::Corrupt(_)), "{e}");
    let p = d.join("size.so");
    patched(&good, &p, |h| h.payload_size = u64::MAX / 2);
    expect_err(Plugin::open(&p, None));

    // Magic.
    let p = d.join("magic.so");
    patched(&good, &p, |h| h.magic = *b"NOTAPLUG");
    let e = expect_err(Plugin::open(&p, None));
    assert!(matches!(e, AotError::NotAPlugin(_)), "{e}");

    // Damaged payload: flip a byte after the header (the payload follows it).
    let mut bytes = std::fs::read(&good).expect("plugin");
    let at = header_offset(&bytes) + Header::SIZE + 4;
    bytes[at] ^= 0x55;
    let p = d.join("payload.so");
    std::fs::write(&p, &bytes).expect("write");
    expect_err(Plugin::open(&p, None));

    // Truncated files.
    let bytes = std::fs::read(&good).expect("plugin");
    for n in [0, 3, 64, bytes.len() / 3, bytes.len() / 2, bytes.len() - 1] {
        let p = d.join(format!("truncated{n}.so"));
        std::fs::write(&p, &bytes[..n]).expect("write");
        expect_err(Plugin::open(&p, None));
    }

    // Garbage and missing files.
    let p = d.join("garbage.so");
    let garbage: Vec<u8> = (0..4096u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    std::fs::write(&p, garbage).expect("write");
    let e = expect_err(Plugin::open(&p, None));
    assert!(matches!(e, AotError::NotAPlugin(_)), "{e}");
    let mut elf = b"\x7fELF".to_vec();
    elf.extend_from_slice(&[2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0]);
    let p = d.join("elf-header.so");
    std::fs::write(&p, elf).expect("write");
    expect_err(Plugin::open(&p, None));
    let e = expect_err(Plugin::open(&d.join("missing.so"), None));
    assert!(matches!(e, AotError::Io { .. }), "{e}");
}

#[test]
fn a_shared_library_that_is_not_a_plugin_is_refused() {
    let d = dir("foreign");
    // A shared library exporting other symbols.
    let src = d.join("lib.c");
    std::fs::write(&src, "int answer(void) { return 42; }\n").expect("write");
    let lib = d.join("libforeign.so");
    let ok = std::process::Command::new("cc")
        .args(["-shared", "-fPIC", "-o"])
        .arg(&lib)
        .arg(&src)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("no C compiler: skipped");
        return;
    }
    let e = expect_err(Plugin::open(&lib, None));
    assert!(matches!(e, AotError::NotAPlugin(_)), "{e}");
}

#[test]
fn a_replaced_plugin_file_is_detected() {
    let d = dir("replaced");
    let path = d.join("ai.so");
    plugin_of(&compiled("return 1", &CompileOptions::new()), &path);
    let first = Plugin::open(&path, None).expect("load");
    // Rebuilt while the first one is loaded: the dynamic loader would hand back the old
    // library for this path.
    plugin_of(&compiled("return 2", &CompileOptions::new()), &path);
    let e = expect_err(Plugin::open(&path, None));
    assert!(matches!(e, AotError::Changed), "{e}");
    drop(first);
    let second = Plugin::open(&path, None).expect("reload after unload");
    let options = RunOptions::default();
    let out = run_ai(
        second.program().expect("program").ai(&options.ai_options()),
        &options,
        &mut NoHost,
    );
    assert_eq!(out.result.as_deref(), Some("2"));
}

#[test]
fn several_programs_in_one_plugin() {
    let d = dir("multi");
    let sources = [
        "return 1 + 2",
        "var a = [3, 1, 2] return arraySort(a)",
        "return 'x' + 4",
    ];
    let cs: Vec<Compiled> = sources
        .iter()
        .map(|s| compiled(s, &CompileOptions::new()))
        .collect();
    let names: Vec<String> = (0..cs.len()).map(|i| format!("p{i}")).collect();
    let programs: Vec<PluginProgram<'_>> = cs
        .iter()
        .zip(&names)
        .map(|(c, n)| PluginProgram::from_compiled(n, c).expect("compiled"))
        .collect();
    let path = d.join("multi.so");
    build(&programs, &path, &BuildOptions::default()).expect("build");
    let info = Plugin::inspect(&path).expect("inspect");
    assert_eq!(info.len(), 3);
    assert_eq!(info[1].name, "p1");
    let plugin = Plugin::open(&path, None).expect("load");
    let options = RunOptions::default();
    for (p, s) in plugin.programs().iter().zip(sources) {
        let got = run_ai(p.ai(&options.ai_options()), &options, &mut NoHost);
        let want = leekscript_vm::run(s, &options);
        assert_eq!(got.result, want.result);
        assert_eq!(got.ops, want.ops);
    }
}

/// A plugin AI releases what it allocated when it is dropped, reference cycles included
/// (NyalephTheCat/leekwars-generator#3).
#[test]
fn plugin_ai_releases_its_cycles() {
    let d = dir("release");
    let code = "class Node { next = null constructor() { this.next = this } } \
                function pairs(integer n) { var keep = [] for (var i = 0; i < n; i++) { \
                var a = [i] var b = [i] push(a, b) push(b, a) \
                var m = [:] var o = {} m[i] = o o.m = m keep = [a, m, new Node()] } return keep } \
                return pairs(2000)";
    let c = compiled(code, &CompileOptions::new());
    let path = d.join("ai.so");
    plugin_of(&c, &path);
    let plugin = Plugin::open(&path, None).expect("load");
    let mut ai = plugin.program().expect("program").ai(&AiOptions::default());
    let ram = ai.ctx().ram.clone();
    for _ in 0..3 {
        let t = ai.run_turn(&mut NoHost, 20_000_000);
        assert!(t.error.is_none(), "{:?}", t.error);
    }
    assert!(ram.live_containers() > 6000);
    drop(ai);
    assert_eq!((ram.used(), ram.live_containers()), (0, 0));
}
