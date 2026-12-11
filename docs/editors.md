# Editors

Editor support comes from one binary, `lsc`: a command-line checker, formatter and runner that
also serves the Language Server Protocol (`lsc lsp`, over stdio). Any LSP-capable editor can use
it; this page covers VS Code and Neovim.

## Installing the CLI

From the repository root:

```sh
cargo install --path crates/leekscript-cli          # installs lsc into ~/.cargo/bin
# or
cargo build --release -p leekscript-cli             # builds target/release/lsc
```

Commands:

| Command | Purpose |
|---|---|
| `lsc check <files\|dirs> [--version N] [--strict] [--manifest FILE] [--root FILE \| --standalone]` | Report diagnostics (official codes) in a compiler-like format; exit code 1 on errors. Each file is checked as part of the programs including it (below), reporting its own diagnostics; a file nothing includes is a program, with all the diagnostics of the files it includes. A directory checks its files that way. `--root FILE` checks them in that program; `--standalone` checks each file on its own. |
| `lsc fmt [--check] <files\|dirs\|->` | Format in place (`-`: stdin to stdout); `--check` only lists the files that would change (exit code 1). |
| `lsc run <file> [--version N] [--strict] [--max-ops N] [--manifest FILE] [--profile [N]] [--profile-out FILE]` | Compile (includes resolved) and run the main block; prints the log, the result and the operation count (`--profile`: the N functions and lines that spent the most; `--profile-out`: the whole profile as JSON, which the editor shows; see [Operation profiles](profiling.md)). Host functions have no implementation here. |
| `lsc lsp` | Start the language server on stdio (`--stdio` and `--clientProcessId=N`, passed by some clients, are accepted). |
| `lsc manifest validate <file>` | Validate a host manifest. |

Includes are resolved from the project root (below): `include("lib/x")` names the file
relative to the including file's folder (a leading `/` starts from the root), as written or
with a `.leek` / `.ls` extension.

### Programs

Leek Wars runs one file per leek, its *program root*; the files it includes (directly or
through other includes) are part of its program and see every class, function and global it
declares, whichever file declares them and whether it is included before or after (class
names are known to the whole program before its statements are read, so `Item? best = null`
parses in a file included before the one declaring `Item`). A file is therefore checked and
analysed through the programs of the roots that include it: the files of its project that no
other file includes and that reach it. A file nothing includes is its own program.

The language server and `lsc check` find the roots the same way, from the include graph of the
project: every `.ls` / `.leek` file under the project root (hidden folders, `node_modules`
and `target` aside), each file's includes read from its current text (unsaved editor changes
included). When several roots include a file, the editor uses the largest program (then the
first by path) for hover, completion and navigation and reports the diagnostics of all of
them; a root can be chosen for the file (VS Code: the status bar item, or the server command
`leekscript.server.setProgramRoot` with the file and root URIs); `lsc check --root FILE` does
the same.

## Project configuration

A `leekscript.toml` file is looked up in the source file's directory and then in each parent;
the directory that holds it is the project root. Without one, the project root is the Git
repository holding the file (the nearest folder with a `.git`, the home folder aside), else
the editor's workspace folder holding it (for `lsc`: the current folder when it holds the
file), else the file's folder. Every key is optional:

```toml
version = 4                              # default version for files without a // @version pragma
strict = false                           # default strict mode
manifest = ".leekscript/manifest.json"   # host manifest, relative to this file

[format]
indent-style = "tabs"                    # or "spaces"
indent-width = 4
max-width = 100
brace-style = "same-line"                # or "next-line"
doc-comments = true                      # normalise and rewrap documentation comments
```

A `// @version:N` or `// @strict` pragma in a file always wins over these defaults.

With `doc-comments` (the default), formatting also tidies documentation comments written over
several lines (`/** … */`, `/*! … */`): every line starts with ` * ` under the opening's `*`,
paragraphs are rewrapped to `max-width` with continuation lines under the text after their
`@command`, consecutive `@param` descriptions are aligned, empty lines are collapsed with one
between the brief and the details. `@code` / `@verbatim` and fenced blocks, indented blocks,
tables, headings and one-line commands (`@file`, `@defgroup`, `@ingroup`…) are kept as
written, list items keep their indentation. Only spaces and line breaks change: the formatter
checks that the comment's words are the same. One-line doc comments and `///` comments are
left as written.

### Host manifest

The toolchain knows only LeekScript and its standard library; it knows nothing about Leek Wars.
The functions and constants a host provides (for Leek Wars, the fight functions such as
`getCell` or `useWeapon` and constants such as `WEAPON_PISTOL`) come from a host manifest, a JSON
file. The manifest is chosen in this order:

1. the editor setting (`leekscript.manifestPath`) or the CLI option `--manifest`;
2. `manifest` in `leekscript.toml`;
3. `.leekscript/manifest.json` in the project root;
4. none: only the standard library is known, and host functions are reported as unknown names.

To get the Leek Wars manifest, run this in a checkout of the fight generator
(`leekwars-generator`):

```sh
cargo xtask manifest --output <project>/.leekscript/manifest.json
```

It exports the fight functions and constants. Parameter names come from the latest game-data
snapshot when one is available (otherwise they stay `arg0`, `arg1`, ...).

## Language server features

- Diagnostics with the official error codes, aware of `include`d files, and the editor's own
  (below); types narrowed by checks (below). A file is analysed in its program (above):
  classes, functions and globals of other files are known everywhere, in hover, definition,
  references, rename, completion, signature help, semantic tokens and inlay hints, and an
  edit (saved or not) of one file updates the diagnostics of the others.
- Hover, with the declaration's documentation comment (below), and Leek Wars game data
  (below).
- Go to definition and find references.
- Navigation: workspace symbols, go to type definition, go to implementation, call hierarchy,
  document highlights, include links, folding and selection ranges (below).
- Completion and signature help; inside `include("…")`, the folders and sources of the
  folder typed so far (`/` and `"` trigger it).
- Document symbols.
- Semantic tokens: classes, functions, methods, properties (`static`, and `readonly` when
  `final`), parameters, variables (globals `static`), host and library names
  (`defaultLibrary`), constants (`readonly`), declarations.
- Rename.
- Formatting (the same formatter as `lsc fmt`, configured by `[format]`), of the whole file or
  of a selection (the statements, or class members, it touches), and on save (below).
- Editing: type hierarchy, include paths updated when files or folders are renamed or moved,
  linked editing of a local's occurrences (below).
- Inlay hints and code lenses (below).
- Operation costs: estimates per function, profiled costs per function and per line, costly
  host functions in loops (below).
- Code actions: quick fixes and refactorings (below).

### Game data

With the Leek Wars game data (the site's public `data/get-all` response, saved as JSON), hovers
and completion show:

- on `WEAPON_…` / `CHIP_…`: the level, TP cost, range and launch pattern, line of sight, area,
  uses per turn, cooldowns and effects (values, duration, targets, modifiers);
- on `EFFECT_…`, `AREA_…`, `LAUNCH_TYPE_…`: what it is and the weapons and chips using it; on
  `STATE_…`: the chips adding it; on `BULB_…`: the summon's chips and characteristics; on
  `ENTITY_…`, `MOB_…`, `EFFECT_TARGET_…`, `EFFECT_MODIFIER_…`: what they stand for;
- on a number given to a `weapon`, `chip` or `item` parameter of a host function
  (`useChip(12, e)`): the item it stands for.

The file is `~/.local/share/leekscript/leekwars-data.json` (`$XDG_DATA_HOME` if set), or the
`gameDataPath` setting:

```sh
curl -s https://leekwars.com/api/data/get-all -o ~/.local/share/leekscript/leekwars-data.json
```

It is reloaded when it changes.

### Operation costs

- **Estimates**: above each function and method, a code lens estimates its operations per call
  (`≈ 12 ops per call`, or `≈ 3 ops + 40 per loop iteration` when it loops): operators as the
  interpreter charges them, host functions at their manifest cost, library functions at their
  fixed cost, user functions at their own estimate (once; recursion counts nothing). Branches
  count their costliest side. It is a guide, not a measure: loop counts and dynamic costs
  (sorting, path searches) are unknown.
- **Profiles**: **LeekScript: Profile Operations (lsc run)** runs the active file with
  `lsc run --profile-out` (host functions have no implementation there: a fight AI stops at the
  first one; profile it with `lab profile --out`) and **LeekScript: Load Operation Profile…**
  loads a profile file (`lsc run --profile-out` or a `lab profile --out` report; names resolve
  against the active file's workspace folder). The lines that ran get a heat map with their
  operations, and the function lenses show the measured operations (`profiled: 2,090 ops
  (96.5%) in 465 calls · 4 per call`). **LeekScript: Clear Operation Profile** removes them.
  The server takes a profile with the command `leekscript.server.loadProfile` (arguments: the
  file, and the project root when the profile has none).
- **Costly calls in loops**: a host function costing 1000 operations or more per call
  (`getCellToUseChip`, `useWeapon`…) called in a loop body is reported
  (`COSTLY_CALL_IN_LOOP`, information).

The setting `opCosts` (on by default) turns the cost lenses off.

### Type narrowing

The editor analyses code in *flow mode* (setting `narrowing`, on by default): after a check,
a variable (or `this.f`, `x.f`, `m[k]`) has the narrowed type in diagnostics, hover,
completion and type navigation, so code that a check makes safe does not warn (strict mode's
`DANGEROUS_CONVERSION…`, `MAY_NOT_BE_INDEXABLE`, member accesses on nullable values…).
`lsc check` keeps the official compiler's narrowing, so that its diagnostics stay identical to
the reference; turning `narrowing` off gives the same in the editor.

On top of the official forms (`x != null`, `x == null` with an early exit, `instanceof`,
`mapContainsKey` / `containsKey`, in `if`, `&&`, `||` and ternaries), flow mode knows:

| Form | Narrows |
| --- | --- |
| `if (x)`, `!x`, `x && …`, `x ? … : …` | a nullable `x` to non-null when true |
| `typeOf(x) == TYPE_ARRAY` (any `TYPE_…`, `==` / `!=`, either order) | `x` to the matching members of its union (an `any` to the type), the others when false |
| `x instanceof C` | when false: removes `C` and its subclasses from a union |
| `isT(x)` with `function isT(p) -> p is T` (v5 type guards) | `x` to `T`, the other members when false |
| `a \|\| b` | what both sides narrow (types joined) |
| `x = value` | `x` to the members of its declared type the value fits (`N? x = …; x = new N()`: `N`) |
| `while (c)`, `for (…; c; …)` | the body by `c`; after the loop (no `break`), by `!c`; `do … while (c)` too |

Narrowings widen back where they may no longer hold: after an `if`, a variable keeps a
narrowing only when every branch reaching the end has it (types joined; a branch ending in
`return`, `break` or `continue` does not count), and what a loop assigns is forgotten before
the loop.

### Editor diagnostics

Besides the compiler's diagnostics, the editor reports (setting `extraDiagnostics`, on by
default; `lsc check` never reports them):

| Code | Severity | What |
|---|---|---|
| `UNUSED_VARIABLE`, `UNUSED_FUNCTION` | hint, faded | A local, global or function nothing refers to, in the whole program (its includes too). In strict mode the compiler reports these itself, as warnings. |
| `UNUSED_PARAMETER` | hint, faded | A parameter of a named function its body never reads. |
| `UNUSED_CLASS` | hint, faded | A class nothing refers to. |
| `UNUSED_INCLUDE` | hint, faded | An include whose files declare nothing the program uses and run nothing at load. |
| `UNREACHABLE_CODE` | hint, faded | Statements after one that always jumps away (an endless `while (true)` without `break`, or an `if` / `else` whose branches all do); the compiler rejects the plain cases itself. |
| `SHADOWED_NAME` | warning | A local or parameter that hides a field of the method's class (constructor parameters aside), a variable of the enclosing function (lambda parameters), a class, or (parameters) a global or function. |
| `DOC_UNKNOWN_PARAM` | warning | A `@param` that names no parameter of the documented function. |
| `DOC_MISSING_PARAM` | hint | A parameter without `@param` in a documentation that documents others. |
| `COSTLY_CALL_IN_LOOP` | information | A host function costing 1000 operations or more called in a loop (not in a function created there). |
| `CIRCULAR_INCLUDE` | warning | An include that leads back to the including file (`a.ls → b.ls → a.ls`). |

Names starting with `_` and functions annotated `@unused` (with their parameters) are never
reported unused. Unused top-level declarations are reported only in programs whose main file
runs code (not in a file of declarations analysed on its own), and in a file included by
several programs only when every one of them leaves the declaration unused.

### Navigation

- **Workspace symbols** (`Ctrl+T`): functions, classes, their members and globals of every
  source in the workspace folders and open files, matched fuzzily (the query's letters in
  order, case aside).
- **Go to type definition**: the class of a variable, field, parameter or call result (each
  class of a union).
- **Go to implementation**: on a method, its overrides in subclasses; on a class, its
  subclasses.
- **Call hierarchy**: incoming calls (the functions and methods that call it, with each call
  site) and outgoing calls, for functions, methods and constructors (`new C()` calls the
  constructor).
- **Document highlights**: the other occurrences of the symbol under the cursor in the file;
  declarations and assignments are writes.
- **Document links**: the path of each `include("…")` opens the included file.
- **Folding ranges**: blocks, argument lists and literals spanning lines, block comments and
  runs of line comments, runs of `include`s, and `// region` … `// endregion` markers.
- **Selection ranges** (expand / shrink selection): word, expression, enclosing expressions,
  statement, block, declaration.

### Editing

- **Type hierarchy** (VS Code: *Show Type Hierarchy*): on a class, a variable or an
  expression of a class type; supertypes are the parent class, subtypes the direct
  subclasses.
- **Renaming or moving files and folders** in the editor (`workspace/willRenameFiles`):
  every `include("…")` that names a moved file is rewritten, keeping its style (relative,
  `/`-rooted, with or without extension), and the relative includes inside moved files are
  fixed too. The editor shows the changes before applying them.
- **Linked editing** (VS Code: `editor.linkedEditing`): typing over a local variable or
  parameter renames its other occurrences in the file as you type.
- **Format selection**: formats the top-level statements the selection touches (inside a
  class, its members), the rest of the file untouched.
- **Format on save**: in VS Code, `"[leekscript]": { "editor.formatOnSave": true }` in the
  settings; in Neovim, call `vim.lsp.buf.format()` from a `BufWritePre` autocommand.

### Code lenses

Above each function, class, method, field, global and main-block variable: its number of
references in the programs containing the file (`2 references`); on a method, `overrides
Parent.m` and `overridden by N`; on a class, its direct subclasses. Clicking one runs
`leekscript.showReferences` (uri, position, locations), which the VS Code extension shows in
the references view (or opens, for one location); other clients show the titles. Setting:
`codeLens` (on by default).

### Inlay hints

- **Variable types**: the inferred type after the name of a `var` declaration with an
  initialiser (`var cells: Array<integer> = …`), of an untyped `global`, and of `var` loop
  variables (`for (var c: integer in cells)`: the key or element type of what is iterated).
- **Parameter names** before the arguments of calls to user functions, methods, constructors
  and host functions (`area(width: 3, height: 4)`), except when the argument already names the
  parameter (a variable, field or call whose name equals, starts or ends with the parameter's,
  case aside: `move(cell)`, `move(fromCell)`). Host parameters without a real name (`arg0`)
  get no hint.
- **Return types** (`-> T`) after the parameters of functions, methods and lambdas without a
  declared one: the union of what their `return`s give (v5's own inference for v5 functions).

`any` and unknown types are never shown. Each kind has an editor setting (initialization
options or `workspace/didChangeConfiguration`, under `inlayHints`):

```json
{ "inlayHints": {
    "variableTypes": { "enabled": true },
    "parameterNames": { "enabled": true, "suppressWhenArgumentMatchesName": true },
    "returnTypes": { "enabled": true } } }
```

All are on by default. When a setting changes, the server asks the client to refresh its hints
(`workspace/inlayHint/refresh`) if the client supports it.

### Code actions

Quick fixes, offered on the diagnostic they fix:

- **Insert missing `;`** where the parser expected one.
- **Remove unused variable / function**: the declaration with its documentation comment;
  when the initialiser has effects (a call, an assignment), **Remove `x`, keep its value**
  keeps it as a statement. Unused parameters can be **renamed to `_p`**.
- **Remove unused include**: an `include` whose files (with what they include) declare nothing
  the rest of the program uses and run nothing when loaded is shown faded (hint
  `UNUSED_INCLUDE`); in a file included by several programs, only when it is unused in all.
- **Add `include("…")`** for an unknown name declared in another file of the workspace (path
  relative to the file, after its last `include`).
- **Change `nmae` to `name`**: for an unknown function, variable, member or static member,
  the known names within a third of its length (one edit at least; case differences are
  free), from what completion offers there.
- **Create field / method `m` in class `C`**: for a member a user class lacks
  (`this.m`, `x.m`; `C.m` gives a `static` one), added at the end of the class in whichever
  file declares it. A called member becomes a method with parameters named after the
  arguments (`it.weigh(3, w)` gives `weigh(arg1, w)`), a field assigned a value gets its
  type (`string label`).

Refactorings, on the cursor or selection:

- **Declare the type**: `var n = 3` → `integer n = 3`; on a function header without a
  return type, **Declare the return type** (`function f() -> integer`). Only types that can
  be written.
- **Declare the element types**: a bare `Array`, `Set` or `Map` declaration whose
  initialiser's type is known (`Array cells = [1, 2]` → `Array<integer> cells`).
- **Extract into variable**: the selected expression into `var value = …` before the
  statement.
- **Extract into function**: selected statements (or an expression) into a new top-level
  function `extracted`, with the outer variables they read as parameters; a variable they
  declare and the rest uses is returned. Not offered when they assign an outer variable,
  `return`, `break` or `continue`.
- **Convert to `for (integer i in [a..b[)`**: a counting loop `for (var i = a; i < b; i++)`
  whose body does not assign `i` (`<=` gives `[a..b]`).
- **Convert to `switch`**: an `if` / `else if` chain comparing one variable to constants
  (`x == 1 || x == 2` gives two `case`s; the final `else` becomes `default`).

### Documentation comments

Declarations (functions, classes, methods, constructors, fields, globals, variables) are
documented with [Doxygen](https://www.doxygen.nl/manual/commands.html) comments: `/** … */` or
`/*! … */` before the declaration, a run of `///` lines before it, or `///<` / `/**<` after it on
the same line. A comment with `@file`, `@defgroup`, `@addtogroup`, `@mainpage` or `@page`
documents a file or a group, not the declaration after it. Commands start with `@` or `\`.

```leekscript
/**
 * @brief Cells reachable from `start`.
 * @param start the mover's cell
 * @param mp movement points
 * @return the reached cells, nearest first
 * @warning Overwrites Geo.dist.
 * @see Geo.dist
 */
static Array<integer> reach(integer start, integer mp) { … }
static integer mark = 0;   ///< Stamp of the last reach().
```

Hover shows the comment as Markdown under the signature: the brief description (`@brief`, or
the first paragraph), the details, the parameters (`@param`, `@tparam`), the result (`@return`,
`@retval`, `@throws`), the contracts (`@pre`, `@post`, `@invariant`), the callouts (`@note`,
`@warning`, `@attention`, `@deprecated`, `@todo`, `@bug`) as quotes, `@see` references as links
to their declarations (`name`, `Class.member`, `Class::member`; a trailing `()` is ignored),
`@code … @endcode` blocks as code, and any other command (`@pure`, `@tune 3`) as a tag. Inline
commands are converted: `@c`/`@p` to code, `@e`/`@em`/`@a` to emphasis, `@b` to bold, `@ref` to a
link. Hovering a parameter shows its `@param` paragraph; an overriding method without a comment
shows the comment of the method it overrides.

Signature help shows the function's comment (without the parameter list) and the `@param`
paragraph of the active parameter; completion items carry the brief description.

In semantic tokens, the commands of documentation comments are `keyword` tokens and the names
after `@param`, `@tparam`, `@retval`, `@throws`, `@p` and `@a` are `parameter` tokens, both with
the `documentation` modifier; the rest of the comment is a `comment` token with that modifier.
The VS Code grammar highlights the same commands, and `@code` blocks, `@see` targets and group
names.

Typing `/**` on the line above a function, method, constructor, class, field or variable offers
a documentation skeleton (completion item `/** */`, triggered by `*`):

```
/**
 * @brief |
 * @param cell (integer)
 * @param units
 * @return (Array)
 */
```

One `@param` per parameter with its written type, else the inferred one when it is known;
`@return` when the function returns a value (with its written or inferred type), not for
`void`. Tab moves through the placeholders. In VS Code, Enter inside the comment continues it
with ` * `.

## VS Code

The extension lives in `editors/vscode/` and is not published on the Marketplace. Build it with
Node.js:

```sh
cd editors/vscode
npm install
npm run compile
npx @vscode/vsce package
code --install-extension leekscript-*.vsix
```

Instead of packaging, you can link the folder into the extensions directory and reload VS Code:
`ln -s "$PWD" ~/.vscode/extensions/nyaleph.leekscript`.

It registers the `leekscript` language for `.leek` (the official compiler's package files) and
`.ls` files, provides TextMate highlighting, and starts `lsc lsp`. Settings:

| Setting | Default | Meaning |
|---|---|---|
| `leekscript.serverPath` | `"lsc"` | Path to the `lsc` binary. |
| `leekscript.manifestPath` | `null` | Host manifest; relative paths resolve against the workspace folder. |
| `leekscript.version` | `4` | Default language version (1 to 5). |
| `leekscript.strict` | `false` | Default strict mode. |
| `leekscript.gameDataPath` | `null` | Leek Wars game data (`data/get-all` JSON) for hovers and completion; default `~/.local/share/leekscript/leekwars-data.json`. |
| `leekscript.site.folder` | `""` | The Leek Wars AI folder the workspace folder syncs with (asked on first use). |
| `leekscript.site.localRoot` | `""` | The local folder synced, relative to the workspace folder (default: the workspace folder). |
| `leekscript.opCosts` | `true` | Operation cost lenses on functions and methods (estimates, or measured once a profile is loaded). |
| `leekscript.narrowing` | `true` | Flow narrowing in diagnostics, hover and completion; off: the official compiler's diagnostics, as `lsc check`. |
| `leekscript.codeLens` | `true` | Reference counts, overrides and subclasses above declarations. |
| `leekscript.extraDiagnostics` | `true` | The editor's own diagnostics (unused declarations, unreachable code, hidden names, documentation parameters, circular includes). |
| `leekscript.inlayHints.variableTypes.enabled` | `true` | Inferred types of `var` declarations and loop variables. |
| `leekscript.inlayHints.parameterNames.enabled` | `true` | Parameter names at call sites. |
| `leekscript.inlayHints.parameterNames.suppressWhenArgumentMatchesName` | `true` | No parameter name when the argument already names it. |
| `leekscript.inlayHints.returnTypes.enabled` | `true` | Inferred return types of functions and lambdas. |
| `leekscript.trace.server` | `"off"` | LSP trace in the output channel (`messages`, `verbose`). |

The command **LeekScript: Restart Language Server** restarts the server, for example after
rebuilding `lsc`. The status bar shows the program of the active file (its root, `standalone`,
or `(+N)` when several programs include it); clicking it (**LeekScript: Choose the Program of
This File…**) chooses the program among them or opens the root or an including file, and
**LeekScript: Open the Program Root File** opens the root. **LeekScript: Profile Operations (lsc run)**, **Load Operation Profile…** and
**Clear Operation Profile** show operation profiles (above).

### Leek Wars site sync

The extension syncs a workspace folder with an AI folder of the farmer's Leek Wars account,
through the site's API with an API key:

- **LeekScript: Set Leek Wars API Key** asks for the key and keeps it in VS Code's secret
  storage: never in the settings, a file or a log. **Forget Leek Wars API Key** removes it.
- **LeekScript: Upload AI Folder to Leek Wars** reads the site's copies (`ai/read-many`),
  lists the local files that differ or are new and, after a confirmation, writes them
  (`ai/write`, which creates new files and folders). A file written before the files it
  includes may report them missing: the files that reported problems are written once more
  at the end. The problems the site reports become diagnostics (source "Leek Wars").
- **LeekScript: Mirror AI Folder to Leek Wars (Upload and Delete)** uploads the same way, then
  lists the site's LeekScript files that are not in the local folder and, after a second
  confirmation, deletes them (`ai/delete`).
- **LeekScript: Pull AI Folder from Leek Wars** reads the site's folder and, after a
  confirmation listing them, updates the local files that differ (and creates the missing
  ones).
- **LeekScript: Show Leek Wars Compile Errors** marks the files the site reports as not
  compiling (`ai/get-farmer-tree`); **Clear Leek Wars Diagnostics** removes these diagnostics.

The site folder is the `leekscript.site.folder` setting (asked on first use, among the
account's folders), the local one the workspace folder (or `leekscript.site.localRoot` in
it). Files map by their path below both. Nothing writes to the site but the upload and
mirror commands, always after a confirmation, and requests start at most 5 per second (a
rate-limited request is retried after the delay the site asks). The output channel "LeekScript Site" lists the
endpoints called.

VS Code shows inlay hints when `editor.inlayHints.enabled` is on (the default).

The extension sends `manifestPath`, `version`, `strict`, `inlayHints`, `extraDiagnostics`,
`codeLens`, `narrowing`, `gameDataPath` and `opCosts` as initialization options, and the
whole `leekscript` section through `workspace/didChangeConfiguration` whenever it changes,
and the program roots chosen per file (`programRoots`: file URI to root URI). It notifies the
server when a `leekscript.toml`, `.leekscript/manifest.json` or source file changes on disk,
and asks the program of the active file with the request `leekscript/programInfo` (`{ uri }`:
the project, the roots with their number of files, the files including it, whether it is
standalone, the root in use and the one chosen).

## Neovim

Neovim 0.11 or later, with its built-in LSP client:

```lua
vim.filetype.add({ extension = { leek = 'leekscript', ls = 'leekscript' } })

vim.lsp.config('leekscript', {
  cmd = { 'lsc', 'lsp' },
  filetypes = { 'leekscript' },
  root_markers = { 'leekscript.toml', '.leekscript', '.git' },
  init_options = {
    manifestPath = nil, -- absolute path, or nil to use leekscript.toml / .leekscript/manifest.json
    version = 4,
    strict = false,
  },
  settings = {
    leekscript = { manifestPath = nil, version = 4, strict = false },
  },
})
vim.lsp.enable('leekscript')
```

Notes:

- `.ls` is also the LiveScript extension; drop `ls = 'leekscript'` if you use LiveScript.
- Format with `vim.lsp.buf.format()` (or map it, or call it from a `BufWritePre` autocommand).
- There is no tree-sitter grammar. Highlighting comes from the server's semantic tokens
  (keywords, strings, numbers, comments, operators and every resolved name), which Neovim
  applies automatically once the server is attached.
