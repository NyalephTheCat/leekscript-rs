# lsx in the language server

`leekscript-ls` serves `.lsx` files with the same features as `.ls` files, plus features
specific to lsx. This page lists them. Tests: `crates/leekscript-ls/tests/lsx*.rs` and
`crates/leekscript-lsx/tests/editor.rs`.

## How an lsx program is analysed

An lsx program is compiled twice, without the optimiser:

- `compile::check` gives the program that runs, lowered to LeekScript 4. Its analysis gives
  the diagnostics.
- `compile::editor` gives a tree close to the sources. It skips the passes that copy code or
  compute it away: value classes, structs, `@inline` blocks, `@comptime`, `@memo`. An `unroll`
  loop stays one loop. This tree gives hover, navigation, completion, hints and lenses.

The server keeps only the occurrences whose text in the sources is their name, or one of
the names lsx makes from it:

- `get_`/`set_` for properties;
- the `Class_`/`m_` prefixes;
- the `_N` and `_` suffixes of the v4 renames.

So a rename never edits generated code. `@define` reads and imported names come from the
front (`Front::defines`, `Front::links`), because the passes remove them from the tree.

## Features

"Before" is the state at `6a030ff`, before this work. At that point, lsx was analysed
through its LeekScript 4 lowering only.

| Feature | .ls | .lsx before | .lsx after |
|---|---|---|---|
| Diagnostics (analysis, compiler) | yes | yes (analysis of the lowering, `lsx` compiler errors) | same, plus editor diagnostics (below) |
| Hover | yes | partial: names the passes rewrite had none (bloom hop.lsx 166 of 390 names, layers 60/253, cell 49/116) | most names (hop 385/390, layers 249/253, cell 115/116); source names in the text; what the build makes of a declaration (below) |
| Go to definition | yes | partial; nothing through imports, properties, `@inline`, `@define` | across modules and imports, properties, `@inline` functions, `@define`, value classes, the prelude |
| References, document highlight | yes | generated names mixed in; imports and defines missing | source occurrences only, across modules |
| Rename, prepare rename | yes | unsafe (could hit generated names) | source names only; a property renames its getter and setter uses |
| Completion | yes | every bundled name of all modules, and generated names | the file's own names and imports under their source names; other modules' exports with an auto-import edit; prelude; v5 and lsx keywords; properties as fields; module paths after `from`; a module's exports inside `import { … }` |
| Signature help | yes | partial | yes (editor tree) |
| Inlay hints | yes | included hints inside generated code | only on code written in the sources |
| Semantic tokens | yes | partial | yes; `@define` reads are read-only constants, properties are properties |
| Document symbols | yes | lowered tree (generated names, no enums or properties) | the file's own parse: value classes, enums with their variants, interfaces, properties, `@packed` fields, `@define`, with signatures |
| Workspace symbols | yes | yes (outline of the sources) | yes (tested) |
| Code lenses (references, op estimate) | yes | on the lowered tree | on the editor tree; after a build, the estimate of the generated code (below) |
| Call hierarchy, type hierarchy, implementation, type definition | yes | partial (lowered tree) | editor tree; call hierarchy tested |
| Document links | `include` paths | none | `from "…"` module paths |
| File rename / move (`willRenameFiles`) | rewrites `include`s | `.lsx` not watched | rewrites the imports of a moved module (without the extension) |
| Code actions, quick fixes | yes | generic fixes only | plus "Import `x` from …" and "Remove unused import" |
| Formatting, range formatting | yes | yes | yes |
| Folding, selection ranges, linked editing | yes | yes | yes |
| Show generated LeekScript (`lsxGenerate`) | n/a | yes (v4 + v5 outputs with source maps) | same, plus Java method sizes and op estimates kept for the editor (below) |

## lsx-specific features

| Feature | Where |
|---|---|
| `@define` hover: written value, its value in decimal and hex, any `--define` override | `docs.rs` (`Sym::Define`) |
| Hover note on what the build makes of a declaration: value class representation, `@packed` bit range in its storage, `@inline`, `@memo`, `@comptime`, `@record`, `@derive`, `@range`, `@cfg`, `@operator`, `@extension`, interfaces | `leekscript-lsx/src/notes.rs` |
| Generated name in hover ("property getter `get_x` in the generated code") | `features.rs` (`lsx_names`) |
| `NOT_IMPORTED` warning: a name declared in another module, used without an import (it compiles silently, bundled) | `lints.rs` |
| `UNUSED_IMPORT` hint, with a fix | `lints.rs`, `actions.rs` |
| Auto-import in completion and as a quick fix (extends an existing import of the module) | `lsxmod.rs` |
| Java method size warning (`JAVA_METHOD_SIZE`) at a function's name, from 75% of 65 535 bytes, after a build | `lsxview.rs` |
| "built: ≈ N ops" lens: the estimate of the generated LeekScript 4 for each function (inlined calls expanded, optimiser applied), after a build | `lsxview.rs`, `lens.rs` |

Build results come from the `leekscript.server.lsxGenerate` command. The VS Code extension
runs it when the generated view is open, and again on each save. These results are shown
only while the file is unchanged since the build.

## Skipped, and why

- **Size warnings and built costs while typing.** The estimates need the optimised program.
  Compiling bloom takes about 37 s in release, for both targets. The unoptimised estimate
  over-reports badly (`bothLevelEven` comes out at 57 kB, but the largest optimised method is
  33 kB). So both features come from the last generated build.
- **A per-function generated view.** `lsxGenerate` already writes the whole output with
  source maps. A view of one function would need new commands in the VS Code extension,
  which this work did not touch.
- **Navigation through alias imports** (`import { a as b }`). Uses of `b` are filtered out
  because their text is not the declared name. They have hover but no references or rename.
- **Untyped member access** (`o.f` where `o` has no known type). It has no hover, as in `.ls`.
  Method return types are not inferred.
- **Struct-variable expansions** happen only in the check tree. The editor tree keeps the
  struct as a class, so hover shows the class, not the variables.
