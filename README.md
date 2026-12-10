# leekscript-rs

An **unofficial** Rust toolchain for LeekScript, the language of [Leek Wars](https://leekwars.com):
parser, analyzer, reference interpreter with exact operation counting, Cranelift compilation,
language server and formatter. Versions **1 to 5** are implemented (the version is a
parameter). Part of the project described in
[leekwars-dev](https://github.com/NyalephTheCat/leekwars-dev).

| Crate | Status |
|---|---|
| `leekscript-syntax` | lexer, parser, typed syntax tree with spans, parse diagnostics — every in-scope conformance case passes |
| `leekscript-runtime` | values, operators, printing (Java `Double.toString`-exact), containers, Java-exact TimSort and `java.util.Random`, operation and RAM accounting hooks, the whole non-fight standard library |
| `leekscript-host` | host manifests: functions (id, typed parameters, fixed cost, version range) and constants as data, with a stable content hash |
| `leekscript-analysis` | name resolution, type inference, every analysis diagnostic with official codes and order |
| `leekscript-vm` | lowering to an IR with static charges placed, reference interpreter with exact operation counts and RAM, host functions dispatched by manifest id, persistent AIs run turn by turn, multi-file programs (`include`), operation profiles by function and line ([profiling](docs/profiling.md)) — conformance (official tests at `87f304f`, the commit the fight generator pins) v1 99.95%, v2–v5 100%, ops exact on every `ops` case |
| `leekscript-fmt` | formatter: comment-preserving, idempotent, token-exact (verified on every conformance snippet), WASM-clean |
| `leekscript-ls` | language server: diagnostics across includes, hover, definition, references, completion, signature help, symbols, semantic tokens, rename, formatting |
| `leekscript-cli` | `lsc`: `check`, `fmt`, `run`, `compile`, `lsp`, `manifest validate` — editor setup in [`docs/editors.md`](docs/editors.md) (VS Code extension in `editors/vscode/`) |
| `leekscript-jit` | Cranelift JIT of the IR as a backend of `leekscript-vm` AIs (`ExecMode::Jit`): bit-for-bit the interpreter's results, errors, operation counts, RAM and logs (differential conformance and random-program tests), native scalars and dynamic values, runtime helpers elsewhere; v1 runs interpreted; not WASM |
| `leekscript-aot` | ahead-of-time compilation of AIs into native plugins (shared libraries, `lsc compile`) with the JIT's code generator, and their checked loader as a `leekscript-vm` backend: bit-for-bit the interpreter ([plugins](docs/plugins.md)); not WASM |
| `leekscript-json` | JSON requests and responses over the toolchain (parse, check, format, run, persistent AIs), shared by the bindings — WASM-clean |
| `leekscript-capi` | C ABI: JSON in and out, opaque AI handles, cbindgen header ([bindings](docs/bindings.md)) |
| `leekscript-py` | Python module `leekscript` (PyO3, maturin), GIL released, type stubs |
| `leekscript-wasm` | wasm-bindgen package for browsers and Node |

## Specification and conformance

The language is specified clean-room in [`docs/spec/`](docs/spec/) (syntax, semantics,
operation counting, standard library), from the official implementation's behaviour with
source citations.

Conformance is measured against cases extracted from the official test suite (≈ 2,300 for v1,
3,250 for v2, 3,500 for v3, 5,450 for v4, 5,050 for v5). The cases and the official implementation are fetched locally, never committed:

```sh
cargo xtask conformance --upstream <checkout of leek-wars/leekscript>   # -> conformance/cases.json
cargo xtask oracle build ...                                            # Java oracle (see oracle/)
```

## Licence

Dual-licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your
option. Not affiliated with Leek Wars.
