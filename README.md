# leekscript-rs

An **unofficial** Rust toolchain for LeekScript, the language of [Leek Wars](https://leekwars.com):
parser, analyzer, reference interpreter with exact operation counting, Cranelift compilation,
language server and formatter. Versions **4 and 5** are implemented from the start (the version
is a parameter). Part of the project described in
[leekwars-dev](https://github.com/NyalephTheCat/leekwars-dev).

| Crate | Status |
|---|---|
| `leekscript-syntax` | lexer, parser, syntax tree, parse diagnostics (in progress) |
| analysis, runtime, interpreter, stdlib, Cranelift, LSP, formatter | planned |

## Specification and conformance

The language is specified clean-room in [`docs/spec/`](docs/spec/) (syntax, semantics,
operation counting, standard library), from the official implementation's behaviour with
source citations.

Conformance is measured against cases extracted from the official test suite (≈ 5,750 for v4,
≈ 5,300 for v5). The cases and the official implementation are fetched locally, never committed:

```sh
cargo xtask conformance --upstream <checkout of leek-wars/leekscript>   # -> conformance/cases.json
cargo xtask oracle build ...                                            # Java oracle (see oracle/)
```

## Licence

Dual-licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your
option. Not affiliated with Leek Wars.
