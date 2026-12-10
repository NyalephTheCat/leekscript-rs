# Compiled AI plugins

An AI can be compiled **ahead of time** into a native shared library (a *plugin*) that a host
loads at run time without compiling anything: crate `leekscript-aot`, command `lsc compile`.
A plugin runs bit-for-bit like the interpreter — results, errors, operation counts, RAM
accounting and logs — because it is the JIT's code (`leekscript-jit`) written to a file
instead of to memory (decision L-003).

```text
lsc compile ai/main.leek [--manifest host.json] [--version N --strict] -o ai.so
lsc run --plugin ai.so
```

```rust,ignore
// Build: any compiled program(s).
let program = PluginProgram::from_compiled("main.leek", &compiled).unwrap();
leekscript_aot::build(&[program], "ai.so".as_ref(), &BuildOptions::default())?;
// Load: checked against the host's manifest, then one `Ai` per entity.
let plugin = Plugin::open("ai.so".as_ref(), Some(manifest.hash()))?;
let mut ai = plugin.program().unwrap().ai(&AiOptions::default());
```

## Pipeline

```text
source ──parse/analyse/lower──► IR ──leekscript-jit code generator (AOT mode)──► object file
                                 │                                                  │
                                 └──── encoded IR, layouts, references (payload) ───┤
                                                                     cc -shared -nostdlib
                                                                                    ▼
                                                                          libai.so (plugin)
```

The code generator is the JIT's, in a mode where the two kinds of addresses the JIT bakes into
code — runtime helpers and IR nodes — are read from a **table** instead. Everything else
(control flow, inline operation charges, native scalars, fallbacks to the interpreter) is the
same code path, so the JIT's differential guarantees carry over; they are checked again on
plugins (below).

The library links **nothing**: no Rust runtime, no C library, no imports at all
(`-nostdlib -Wl,-z,defs`). The runtime stays in the loading process; the plugin's code reaches
it only through C function pointers.

## What a plugin contains

| Exported symbol | Kind | Content |
|---|---|---|
| `lsai_header` | read-only data (80 bytes) | the header |
| `lsai_payload` | read-only data | the payload |
| `lsai_body_<p>_<f>` | function | the body of function `f` of program `p` |

A plugin holds one or more programs (an AI is one program; tests batch hundreds per library).

### Header

All integers little-endian; `leekscript_aot::abi::Header` is the `#[repr(C)]` description.

| Offset | Size | Field |
|---|---|---|
| 0 | 8 | magic `LSAIPLUG` |
| 8 | 4 | ABI version (`abi::ABI_VERSION`, currently 4) |
| 12 | 4 | header size (80) |
| 16 | 32 | toolchain, NUL-padded (`leekscript-aot <version>`) |
| 48 | 4 | number of runtime helpers at the start of the table |
| 52 | 4 | number of programs |
| 56 | 8 | helper fingerprint: FNV-1a 64 of the helpers' names and C signatures, in table order, and of the runtime layout the code works with in place |
| 64 | 8 | payload size |
| 72 | 8 | payload checksum (FNV-1a 64) |

### Payload

LEB128 integers (zigzag for signed ones), strings as length + UTF-8.

```text
payload  := target-triple:str  isa-features:[str]  programs:[program]
program  := name:str  version:u32  strict:bool  manifest-hash:(0 | 1 u128-le)
            ir:bytes  bodies:[0 | 1 temps:u32 iters:u32 dyn-slots:[slot:usize temp:u32]
                                     params:[slot:usize temp:u32]]
            references:[kind:u8 ordinal:u32 | 255]
```

* **target and ISA features**: the code is generated for the building host's CPU (Cranelift's
  native ISA); the loader refuses another target triple or features its CPU lacks.
* **ir**: the lowered program (`leekscript_aot::codec`), needed at load time because the
  interpreter still performs calls, runs the constructs the code generator hands to it whole,
  and the helpers operate on IR nodes. Constants that are one object in the program (string
  literals are interned: string identity decides some equality charges; big integers;
  host-function values) are one object again after decoding. Library functions are stored as
  their index in the library registry of the toolchain build.
* **bodies**: per function, whether it is compiled and the layout a call needs
  (`leekscript_vm::BodyLayout`: value temporaries, `for … in` walks, dynamic slots — the
  locals the body keeps in temporaries, dropped with the frame —, parameters the body reads
  from temporaries, bound straight into them by the call, and the number of frame slots
  the body uses). Version 1 programs have no compiled body (cell model: interpreted, like
  the JIT).
* **references**: the table entries after the helpers — an IR node (kind: 0 expression,
  1 statement, 2 place, 3 conversion, 4 callee, 5 member name; ordinal in the depth-first
  order of `leekscript_jit::aot::NodeTable`) or `255`, a fresh inline cache of a field read
  (`leekscript_jit::FieldCache`).

### Bodies and the table

```c
int32_t lsai_body_P_F(void *body, int64_t *ops_counter, int64_t *ops_limit,
                      const struct native_ctx *ctx, const uintptr_t *table);
// 0: end of body, 3: `return` (value stored in the body), 4: error (recorded in the body)
struct native_ctx { void *temps; const void *this_value; int64_t class; const void *globals; };
```

`ctx` (`leekscript_jit::NativeCtx`) gives the body's value temporaries, `this`, the reading
class and the globals: the code reads and writes values in place (below).

`table[0 .. helpers)` are the helpers of the loading process (`extern "C"` shims over the
interpreter's `Body` operations, the same functions the JIT calls directly), followed by the
program references resolved against the program decoded from this very plugin, and caches the
loader allocates. The loader builds one table per loaded program and passes it to every body;
the plugin has no global state, so loading the same plugin twice gives two independent
programs.

## Loading and what is checked

`Plugin::open(path, manifest_hash)` reads the file and checks, **before** handing it to the
dynamic loader (nothing of a refused file runs):

1. it is a shared library (ELF, Mach-O or PE) exporting `lsai_header`;
2. magic, ABI version, header size;
3. toolchain version (the IR encoding and the helpers' semantics belong to one toolchain);
4. helper count and fingerprint;
5. payload present, of the announced size, with the right checksum, and decodable;
6. target triple and CPU features;
7. every program was compiled against the host's manifest (`HostManifest::hash`; `None` for
   no host — a program compiled without a host is refused by a host and conversely).

Then the library is opened (`libloading`), its in-memory header compared with the checked file
(a dynamic loader returns an already loaded library of the same name, possibly an older file:
refused as `AotError::Changed`), the body symbols resolved and the tables built. Every refusal
is an `AotError` with a message telling what differs; truncated and garbage files are refused
the same way (tests: `crates/leekscript-aot/tests/plugin.rs`).

A plugin is native code running in the process: load only plugins you built. The checks guard
against mistakes (stale or foreign files), not against a malicious library.

### Values in place

Compiled code (JIT and plugins alike) reads instance fields and array elements without a
helper call when it can: `Value` has a fixed layout (`repr(C, u8)`: a tag byte, the payload at
8), and the rest — where an `Rc` keeps its strong count and its value, where an instance keeps
its class and fields, an array its elements, a vector its buffer and length — is **measured**
on live values once per process (`leekscript_jit` `native::layout`) and checked; without a
layout the code generator only emits helper calls. A plugin bakes the measured offsets into
its code, so they are part of the helper fingerprint: a host whose layout differs refuses it.
Reference counts are updated in place as cloning and dropping would; the last reference is
always dropped by a helper (the value is freed and its RAM given back at the same point as in
the interpreter).

## Versioning

`abi::ABI_VERSION` is bumped whenever the header, the payload encoding, the body signature, the
table layout or the meaning of a helper changes; the toolchain version is checked too, and the
helper fingerprint catches any change of the helper list or signatures, or of the runtime
layout, automatically. Plugins
are build artefacts: rebuild them with the toolchain that loads them.

## `unsafe`

Decision D-036: `unsafe` is denied in `leekscript-aot` except four blocks, each with a
`// SAFETY:` comment: opening the library (it has no initialiser: checked file, linked without
any runtime), looking up and reading the loaded header (a data symbol of known size, two
blocks), and resolving each body symbol as an `AotEntry` (the code generator's signature,
called only with the exclusive body, the operation counter and the program's own table). The helpers' side (`Body` pointer, node
addresses) is the JIT's existing `unsafe` in `leekscript-jit`.

## Verification

* `crates/leekscript-aot/tests/differential.rs`: every conformance case at every version it
  applies to, compiled into plugins (400 programs per library), loaded back and run from the
  decoded program: identical to the interpreter on every observable, same pass rates
  (v1 2,344/2,345, v2–v5 100%); every program's IR also survives an encode / decode / encode
  round trip unchanged.
* `crates/leekscript-aot/tests/fuzz.rs`: the JIT's random-program generator through plugins.
* `crates/leekscript-aot/tests/plugin.rs`: hosts and persistent globals, several programs per
  plugin, and the refusals (manifest, ABI and toolchain versions, helpers, checksum, size,
  magic, damaged payload, truncated and garbage files, a foreign shared library, a file
  replaced while loaded).
* The fight generator grades plugin fights against the Java generator
  (`cargo xtask oracle compare <scenarios> --plugin`).

## Performance

Fight generator, AI verdant, one thread (`cargo xtask oracle bench`, 2026-12-09): loading the
plugin takes **0.6 ms** where compiling the source takes 4.7 ms and compiling it with the JIT
194 ms more (building the plugin: 219 ms, once); fights run at the JIT's speed (20 fights:
interpreter 92.7 s, JIT 37.8 s, plugin 38.1 s).

Compiled code spends most of its time in the runtime it calls (calls, member and element
reads, conversions, copies and drops of values), so the interpreter's costs are the plugin's
too. Cutting them (2026-12-10: no allocation per call, inline scalar copies, drops and
conversions, cached field and static lookups) made 8-fight sets 1.10–1.13× faster with verdant
and 1.27× with sprout in JIT and plugin modes, 1.24–1.28× in the interpreter. Then the code
itself took over the common cases in place (values in place, above): 28–38 % fewer
instructions and 1.29–1.72× fewer cycles on the same sets (sprout's deployed version),
plugins gaining the most. Then the calls (2026-12-10: parameters bound in place into compiled
bodies, one helper per kind of callee, method caches per call site, returned values, field
writes and `abs` / `min` / `max` / `count` in place): 13–21 % fewer instructions, 1.13–1.29×
fewer cycles; details in the fight generator's `docs/performance.md`.

## Platforms

| Platform | Status |
|---|---|
| Linux x86-64 | supported and tested (`cc -shared -nostdlib -Wl,-z,defs`) |
| Linux aarch64 | expected to work (same path; Cranelift supports it), untested |
| macOS | link command written (`cc -dynamiclib -nostdlib`), untested |
| Windows | link command written (`link.exe /DLL /NOENTRY /NODEFAULTLIB /EXPORT:…`), untested |
| WASM | no: native code only (hosts fall back to the interpreter, as with the JIT) |

The linker is `$LEEKSCRIPT_AOT_CC`, else `$CC`, else `cc` (`link.exe` on Windows), or
`BuildOptions::linker`.

## Relation to the design

The project design (leekwars-dev `docs/design/ai-plugins.md`) sketched an instance-level ABI
(`lsai_new` / `lsai_turn`) with the runtime linked into the plugin. Plugins here are
body-level instead: the runtime is not linked in (no Rust ABI crosses the boundary, nothing
duplicated), the host keeps the AI instance (`Ai`, its persistent state, the operation and RAM
accounting) and the plugin only provides compiled bodies behind the same `Backend` interface as
the JIT. Operation counting is exact, not approximate. The manifest hash check and the version
check are as designed.
