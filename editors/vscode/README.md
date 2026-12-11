# LeekScript for VS Code

Syntax highlighting for LeekScript (`.leek`, `.ls`) and a client for the leekscript-rs language
server (`lsc lsp`): diagnostics, hover, go to definition, references, completion, signature help,
symbols, semantic tokens, rename, formatting (file, selection, on save with
`"[leekscript]": { "editor.formatOnSave": true }`) and inlay hints (inferred types, parameter names,
return types).

Doxygen documentation comments (`/** … */`, `///`, `///<`) are highlighted (`@brief`, `@param name`,
`@return`, `@note`, `@code … @endcode`, …) and shown as formatted Markdown in hovers, signature
help (the active parameter's `@param`) and completion (the brief description).

## Requirements

The `lsc` binary, on `PATH` or set with `leekscript.serverPath`. From the repository root:

```sh
cargo install --path crates/leekscript-cli
```

Without it the extension still highlights syntax but reports that the server could not start.

## Settings

| Setting | Default | Meaning |
|---|---|---|
| `leekscript.serverPath` | `"lsc"` | Path to the `lsc` binary. Changing it restarts the server. |
| `leekscript.manifestPath` | `null` | Host manifest JSON (functions and constants of the host, e.g. the Leek Wars fight functions). Relative paths resolve against the workspace folder. When unset, the server uses `manifest` in `leekscript.toml`, then `.leekscript/manifest.json` in the project root. |
| `leekscript.version` | `4` | Language version (1 to 5) for files without a `// @version:N` pragma. |
| `leekscript.strict` | `false` | Strict mode for files without a `// @strict` pragma. |
| `leekscript.gameDataPath` | `null` | Leek Wars game data (the site's `data/get-all` JSON): weapon and chip statistics and constant meanings in hovers and completion. Default: `~/.local/share/leekscript/leekwars-data.json`. |
| `leekscript.site.folder` | `""` | The Leek Wars AI folder this workspace folder syncs with (asked on first use). |
| `leekscript.site.localRoot` | `""` | The local folder synced, relative to the workspace folder. |
| `leekscript.opCosts` | `true` | Operation cost lenses on functions and methods: estimates, or measured once a profile is loaded. |
| `leekscript.narrowing` | `true` | Types narrowed by checks (`if (x)`, `typeOf`, `instanceof`, guards, assignments, loops) in diagnostics, hover and completion; off: the official compiler's diagnostics. |
| `leekscript.codeLens` | `true` | Reference counts, `overrides` / `overridden by` and subclasses above declarations. |
| `leekscript.extraDiagnostics` | `true` | Also report unused declarations and includes (faded), unreachable code, hidden names, `@param`s that do not match, circular includes. |
| `leekscript.inlayHints.variableTypes.enabled` | `true` | Inferred types after `var` names and loop variables. |
| `leekscript.inlayHints.parameterNames.enabled` | `true` | Parameter names before call arguments. |
| `leekscript.inlayHints.parameterNames.suppressWhenArgumentMatchesName` | `true` | Hide the name when the argument already says it (`move(cell)`). |
| `leekscript.inlayHints.returnTypes.enabled` | `true` | Inferred return types of functions and lambdas without a declared one. |
| `leekscript.trace.server` | `"off"` | Log the LSP traffic in the "LeekScript" output channel (`messages`, `verbose`). |

The command **LeekScript: Restart Language Server** restarts the server, for example after
rebuilding `lsc`.

A file is analysed as part of the program that includes it (the file of the project that
nothing includes and that reaches it through `include`s), so it knows the classes, functions
and globals of its sibling files. The status bar shows that program (`sprout.ls`;
`standalone` for a file nothing includes; `(+1)` when several programs include it) and its
tooltip lists the programs, the files including this one and the project. Clicking it (or
**LeekScript: Choose the Program of This File…**) picks the program to analyse the file with
when several include it (kept per workspace), or opens the program's root or an including
file; **LeekScript: Open the Program Root File** opens the root. The project is the folder of
`leekscript.toml`, else the Git repository, else the workspace folder.

**LeekScript: Profile Operations (lsc run)** runs the active file with `lsc run --profile-out`
and **LeekScript: Load Operation Profile…** loads a profile (`lsc run --profile-out` or
`lab profile --out` JSON): each line that ran gets a heat map with its operations, and the
function code lenses show the measured costs (estimates otherwise). **LeekScript: Clear
Operation Profile** removes them.

**LeekScript: Set Leek Wars API Key** keeps a Leek Wars API key in VS Code's secret storage
(never in the settings or a file). Then **Upload AI Folder to Leek Wars** writes the local
files that differ from the site's or are new (after a confirmation listing them; the site's
problems become diagnostics), **Mirror AI Folder to Leek Wars** also deletes the site's files
absent locally (after a second confirmation listing them), **Pull AI Folder from Leek Wars** updates the local files from the site
(after a confirmation), and **Show Leek Wars Compile Errors** marks the files the site cannot
compile. The site folder is `leekscript.site.folder` (asked on first use). Requests start at
most 5 per second.

## Building and installing

```sh
npm install
npm run compile
```

Then either package and install it:

```sh
npx @vscode/vsce package
code --install-extension leekscript-*.vsix
```

or link the folder into the extensions directory and reload VS Code:

```sh
ln -s "$PWD" ~/.vscode/extensions/nyaleph.leekscript
```

The extension is not published on the Marketplace.

See also the [editor setup guide](../../docs/editors.md).
