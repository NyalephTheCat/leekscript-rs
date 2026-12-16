# lsx

lsx is a superset of LeekScript compiled to plain LeekScript 4 and 5 (unofficial; crate
`leekscript-lsx`). Sources are LeekScript with the version 5 grammar, `include` kept, the
library called in its free form (`push(a, x)`, `count(a)`: valid in 4; the v5 output gets the
namespace form), and annotations with a compile-time meaning. The goal: write code the way it
reads best, and get what a careful hand would write for the operation counter.

```leekscript
include("geo")

@define global DEBUG = false

@record class Pos { integer x integer y }

@memo function distance(integer a, integer b) { return getCellDistance(a, b) }

@inline function far(Pos p, integer r) { return p.x * p.x + p.y * p.y > r * r }

var p = new Pos(2, 3)
if (DEBUG) debug("at ${p}")
```

## Building

```text
lsc lsx build main.lsx            # build/main.v4.leek, build/main.v5.leek (+ .map.json)
lsc lsx build main.lsx --target 4 -o out -D DEBUG=true -F boss
```

| Option | Meaning |
|---|---|
| `-o DIR` | output folder (default `build/` next to the file) |
| `--target N` | output version, repeatable (default 4 and 5) |
| `-D NAME=VALUE` | value of a `@define` constant |
| `-F NAME` | enable the `@cfg("NAME")` declarations |
| `--debug` | debug build: keep `@debug` code and `assert` checks (the feature `debug`) |
| `--profile` | profiling build: calls, inclusive and exclusive operations per function (`main` for the top level), and per statement of the `@profile` functions, as `debug` lines `prof …` / `prof-line …` at the end of each turn. The instrumentation's cost is calibrated each turn and taken out (exact up to the call itself) |
| `--no-comments` | leave the source comments out (by default, comments standing on their own lines are printed before the statement, function or member they precede; a blank line between them and the code is kept) |
| `--strict` | the AI runs in strict mode: the optimiser keeps every static type (and can do more) |
| `--split` | v4 output as one file per source module (`perceive/reach.v4.leek`, with its `.map.json`), the main file including each (`include("perceive/reach.v4.leek")`) where its code ran in the bundle: the same program, readable next to the sources. Functions move to their module's file; globals, classes and top-level code keep their order (a module's that interleave with another file's stay in the main file); the build-time table classes (`Lsx`, `Lsx2`) and the prelude stay in the main file; a module left with nothing (all inlined or tabulated) has no file. v5 output stays one bundle |
| `--no-opt` | the program as written, without the optimiser |
| `--manifest FILE` | host manifest (fight functions) for checking the outputs |

Each output is checked as the game would check it; the summary line counts what the optimiser
rewrote. A source map (`<stem>.vN.map.json`: output line → file and line) goes with each output.

## Language

| Feature | What it becomes |
|---|---|
| `include("x")` | bundled into one file (`x.lsx`, `x.leek` or `x.ls`) |
| `import { a, b as c } from "m"`, `import * as M from "m"`, `export …` | modules bundled into one file, each once: names a module does not export stay its own (renamed `m_name` when another file declares the name), `M.a` becomes the bundled name, a module's top-level `var` becomes a `global` (module state, set once) |
| bare members | inside a class, a bare name of one of its members (fields, its parents' too, and methods called with a matching arity) that no local hides is the member: `this.name` / `Class.name` is written when a top-level name of the bundle would capture it (LeekScript reads the top-level one first) |
| `@define global NAME = literal` | the literal at every read; `-D` overrides it; `if (NAME)` folds away. The value may be an unrolled range `unroll(a, b)` of literals, named for its loops (`@define global WORDS = unroll(0, 12)`, `for (var i in WORDS)`) |
| `@cfg("feature") function …` | kept only when the build enables `feature` |
| `var [a, _, c] = e`, `[a, b] = e` | destructuring: a temporary and its elements (`var a = x, c = z` for an array literal); `[a, b] = [b, a]` swaps |
| `@extension function sum(Array a)` | also called `xs.sum()` (→ `sum(xs)`, chains too); no class of the program may have a method of that name |
| `@operator("+") Vec plus(Vec o)` in a class | `a + b` calls `a.plus(b)` when `a` is known to be a `Vec` (typed, a local only given `Vec`s, a method declared to return one); `a += b` → `a = a.plus(b)`; operators `+ - * / \\ % ** < <= > >= == != & \| ^ << >>`, unary `-` (no parameter) |
| `interface I [extends J, K] { m(); d() { … } }`, `class C [extends P] implements I, J` | bodiless methods are required (by name and argument count, inherited ones count), methods with a body are defaults copied into classes lacking them; erased: a type `I` becomes `any`, `x instanceof I` tests the implementing classes |
| `function sum<T>(Array<T> xs, T zero)` (generic) | monomorphised when the body names `T` as a value (`T.zero()`, `new T()`) or the program overloads operators: one copy per type the arguments give `T` (`sum_Vec`), where `T`-dependent code resolves (operators, `T.zero()` → `Vec.zero()`); copies keep erased types in the output and a copy nothing changed in is dropped for the original |
| `[e for x in xs if c]`, several `for` / `if` clauses, `for k : v in m` | an array; where the comprehension is the first thing its statement evaluates (a `var` / assignment / `return` / `if` condition, a left operand, a first non-literal argument) it becomes loops before the statement (`var ys = [...]` fills `ys`), elsewhere an immediately called function |
| `xs \|> f`, `xs \|> f(a)` | `f(xs)`, `f(xs, a)`; binds looser than `\|\|` (`y = xs \|> f` assigns the result), chains left to right |
| `enum Shape { Circle(r), Rect(w, h), Empty; area() { … } }` (payload enum) | values are tagged arrays (`Circle(2)` → `[0, 2]`, `Empty` → `[2]`); `match (s) { Circle(r) -> …, Rect(w, _) -> …, _ -> … }` binds fields, must cover every variant without `_`, becomes a ternary chain on `s[0]` (a non-variable subject is stored first); methods become functions (`s.area()` → `Shape_area(s)`) resolved by static type (declared, constructed, or inferred for a local; unknown → error); variants usable bare (`Circle(2)`) when the name is otherwise free; an exported enum's variants can be imported (`import { Shape, Circle } from "shapes"`) |
| `Option` / `Result` (prelude, included when named) | `Some(x)` → `x`, `None` → `null` (an Option cannot hold null), `Ok(v)` → `[0, v]`, `Err(e)` → `[1, e]`; methods `isSome isNone unwrap unwrapOr unwrapOrElse expect map andThen filter orElse okOr` / `isOk isErr unwrap unwrapOr unwrapOrElse expect unwrapErr map mapErr andThen ok err`; the unused ones are dropped |
| `var v = f()?` (also `v = f()?`, `f()?`, `return f()?`; the `?` ends the expression) | on an Option: `var t = f(); if (t == null) return null; var v = t;`; on a Result: `if (t[0] == 1) return t;` then `t[1]`; the operand's type must be known |
| `@debug function …`, `assert(c[, message])` | kept only in debug builds (`--debug`): `@debug` declarations (and statements calling `@debug` functions), checks as `if (!(c)) debugE("Assertion failed: …")`; release builds drop them, arguments not evaluated |
| `@comptime global T = f()` | optional: plain globals and calls are evaluated automatically when every target gives the same value (see automatic build-time evaluation below); `@comptime` forces it (an error when it cannot be), with version 5 semantics. Evaluated at build time; a table (or a big integer) becomes a `static final` field (1 operation to initialise, 0 to read), with the global's declared type (`@comptime global Array<big_integer> M`: v4 computes big-integer bitwise operators correctly on typed values only) |
| `@comptime function f()` | build time only (optional too: pure functions called with literal arguments are evaluated automatically); a call with literal arguments (after `@define`, unrolling and folding) is replaced by its result |
| `@inline function f(a) { return e }` | `e` at each call (a call costs 1); an argument used several times must be simple (a variable, a literal, or `a[k]` with a literal `k` when the body neither assigns nor calls anything but such functions) |
| `@inline function f(a, b) { statements }` | a block function: each call (a statement) becomes the body in a scope block. Parameters name the arguments: one the body assigns is the argument itself (a variable, element or field: the caller's is updated); variables, literals, `this` and `a[k]` (literal `k`) stand in directly (arrays updated in place); other arguments are evaluated once, in order, into locals. The body may end with `return e` (its only `return`): the call then also stands as `return f(…)`, `x = f(…)` or `var x = f(…)` (the body, then `var x = e`), and inside any expression: `if (f(a))`, `x + f(a)`, `a && f(b)`, `c ? f(a) : g(b)`, `while (f(a))` run the bodies first, in evaluation order, the short-circuited sides only when evaluated (not in `do … while` / `for` conditions; in `place op= e` only for a variable or `a[k]` place and an `e` whose calls assign nothing but their own variables). A lambda argument `(u, v) -> e` is `e` where the parameter is called (it sees the caller's build-time values, an unrolled index); one with a statement body `(i) -> { … }` called as a statement is its statements. Parameter types serve the passes before (`Hop h`: `h.near(…)` is `Hop`'s method) and go with the expansion; no defaults. The body's variables are renamed where taken. Expanded before unrolling, so `unroll` loops see the arguments |
| `@memo function f(…)` | results cached per turn (`@memo("fight")`: per fight) |
| `@record class C { … }` | constructor from the fields, `copy`, `equals`, `hash`, `compare`, `string` |
| `get [T] p() {…}`, `set p(v) {…}`, `static get P() {…}` | properties: `o.p` calls the getter, `o.p = e` the setter (a statement), `o.p op= e` / `o.p++` both (receiver a variable, `this` or a simple member chain); resolved by `o`'s static type, `C.P` for static ones. A field of the same name is the storage: inside that property's accessors `p` is the field, elsewhere (in the class too) the accessors are used. Getters of one `return` are inlined. `get p` / `set p` without body: the default side, reading / writing the field `p` directly (what a side without an accessor does) |
| `@packed("s", bits) integer p` | `p` stored in `bits` bits of the integer field `s` (packed fields of one storage in declaration order from bit 0, at most 64): a getter `(s >> off) & mask` and a setter `s = (s & ~(mask << off)) \| (v << off)` with the mask pre-negated. Values unsigned and must fit; initialisers integer literals. In a `@value` class the storage is the value: a struct in one integer |
| `@value class C { T f … }` | erased newtype: a value *is* its one field (`new C(x)` → `x`, `v.f` → `v`, type `C` → `T`, untyped locals of `C` declared `T`); methods → functions by static type (`v.m(a)` → `C_m(v, a)`, one-`return` methods inlined); a method assigning the field changes the value: called as a statement, `v.m(a)` → `v = C_m(v, a)`. Static members stay (`C.EMPTY`). An `@inline` method with a statement body is a block function over the value (`h.near(layer, u)` with `h` a global `new Hop(3)`: the body with `r` = 3, its build-time tables folded in): objects that exist only in the source. No constructor, interface or type parameter; `==` compares fields |
| `@value class D extends C` (C a one-field `@value` class) | D is C's field (it declares none) with the methods of C it does not redefine; a D stands where a C is expected (`Item i = weapon`). Calls resolve by static type, so a redefinition specialises: it must give C's result on D's values (`Weapon.cost` = `getWeaponCost(id)` for `Item.cost`). Inherited methods keep calling C's members inside. A non-value class may not extend a `@value` class |
| `@range(n)` / `@range(lo, hi)` on the field of a `@value class` | the field is always in `0 … n - 1` (`lo … hi - 1`): when optimising, each instance getter or method without parameters that does not change the value and costs more than a table read (`id \ 35`, not `id << 1`) becomes a build-time table `Lsx.C_p` (`c.row` → `Lsx.Cell_row[c]`), placed after the globals its formula reads; a getter built on others uses their tables. A table that cannot be computed at build time (it reads run-time values) or holds containers (sharing them would change what callers see) is dropped: the getter computes its formula |
| `@value class C { T1 f1 … Tn fn }` (n ≥ 2) | a struct of variables: `C x = new C(a, b)` → `T1 x__f1 = a; T2 x__f2 = b`, `x.f` → `x__f` (read and written), `C p` parameters → one per field, `return` of a `C` → the array of the fields (the tuple pass then returns one through the result, the others through globals), callers destructure. Methods → functions over the fields first (`x.m(a)` → `C_m(x__f1, …, a)`); they may not assign the fields (return a new value). Assignment copies (value semantics). Values may only be declared, assigned, returned, passed to `C` parameters, or used through fields and methods: storing them in arrays, maps or fields, comparing or converting them is an error. A global `global C X = new C(…)` is a global per field (`X__f`), a variable of `C` in every function (state shared between functions). Fields typed, no initialisers; no constructor, parent, interface or type parameter; an `@inline` method with a statement body may assign the fields (a block function over the receiver's variables: `sq.widen(r)` updates `sq__…`). An `@inline` function or method whose body is `return new C(…)` builds the value in place where it is called (`Square s = hop.square(u, v)` → the fields' variables from the construction), when each argument is simple or used once, at most one of them not simple |
| `@derive("copy", "equals")` | the named methods only; called methods are generated anyway |
| `enum Dir { N, S }` | v5: as is; v4: integer or string constants with `static final` tables |
| `@flags enum Perm { R, W, X }` | constants without a value get the bits 1, 2, 4, … (`Perm.R \| Perm.X`, `(p & Perm.W) != 0`) |
| `match` on enum constants | a `match` whose patterns are all constants of one (non-`@flags`) enum must list them all or have `_`: a missing constant is an error |
| v5 syntax (`match`, `"${x}"`, `for x in a`, scope blocks, generics, variables shadowing functions or globals) | lowered for the v4 output |
| `Array.push(a, x)`, `Math.sqrt(x)` | v4: `push(a, x)`, `sqrt(x)` (same cost) |
| `s.length()`, `xs.push(x)` (v5 method form) | v4: `length(s)`, `push(xs, x)` when the receiver's type is known (declared, or inferred for a local or a `for` variable over typed elements); a library method name on a value of unknown type that no class declares is an error (v4 would fail at run time) |
| `for (var i in unroll(n)) body` | one copy of `body` per value, `i` a literal in each (`unroll(a, b)`, `unroll([x, y])`, `unroll(f(…))` with `f` `@comptime`, which may read globals holding literals; the values may be arrays of literals, which an inner `unroll(g[1])` loops over: `[x, y][k]` folds; with a key, the key is the position): no loop costs, and indexes fold. At most 4096 copies; the body may not `break`/`continue` the loop or assign `i` |

## Optimiser

Every rewrite keeps results and errors; it is taken when it saves operations (checked on the
conformance cases: same results, fewer operations).

| Pass | Rewrite |
|---|---|
| inlining | small functions and getters inlined at their calls |
| null tests, compound assignments, halvings, shifts | `x != null` in conditions, `x = x + y` → `x += y`, `/ 2` → `* 0.5`, integer `* 2ᵏ` → `<< k` |
| constructors | constructor assignments of constant-ish values become field initialisers (free) |
| copies | `clone(instance)` through the field initialisers |
| caching | repeated reads (`this.f`, `o.f`, `count(a)`, `a[i]`, build-time tables `Lsx.T[i]`) cached in locals out of loops and across runs of statements, when nothing in between can change them |
| specialisation | a function or static method called with a literal argument gets a copy with it folded in, when that removes branches |
| statement inlining | a function or method whose body is one expression statement (a setter: `this.f = …`, one assignment into a field) is inlined where its call is a statement; arguments of untyped parameters must be `any` statically (a typed field converts by static type) |
| automatic build-time evaluation | `global X = e` (before any top-level code, never assigned or written into, not named like a class member or library function) with `e` pure becomes `Lsx.X`, a static final field of its declared type holding the value (a global left to run time stops the later ones only when its value calls something); a call of a pure function with literal arguments (build-time scalar globals count) becomes a field holding its scalar result, or its table where nothing can change it (read through indexes down to a scalar, `band(3)[u][i]`, or copied, `clone(band(3)[u])`): equal tables share one field named after the call (`Lsx.band_3`). Pure: no global, static, object, output, clock, operation count or random draw; mutating functions never touch tables. Evaluated in every target version, lowered as its output is (they must agree, and a logged run-time error leaves it to run time); not in strict mode. The host's constants (game constants, from the project's manifest with `lsc lsx build`) count as pure: the evaluation uses their values, the outputs keep their names |
| automatic unrolling | `for (var i = a; i < b; i++)` with literal bounds, at most 8 iterations and 240 expression nodes in all, is unrolled like `unroll(a, b)`; not when the body breaks, continues, returns, assigns the index, redeclares it or makes a function |
| push loops | `var a = []` then `for (var i = 0; i < N; i++) push(a, v)` (`a.push(v)`, `a += v`) with literal `N` and scalar literal `v` becomes `fill(a, v, N)` (`Array.fill` in v5): ~1 operation an element instead of ~5 |
| automatic value classes | a class with one primitive field set only by `constructor(T x) { this.f = x }`, never written after, whose instances only ever stand where a value would do (receivers, `C`/`C?`/`Array<C>` destinations, `== null`) is made `@value`: no object at run time. `==` between instances, string conversion, system functions or untyped slots keep it an object |
| inferred types | an untyped local only ever holding instances of one class is declared `C` (`C?` if a value may be null), and one only holding big integers `big_integer`: methods called on it inline, and v4 big-integer bit operators see a typed operand (other scalars stay `var`; differs from the source only after an AI error, which a typed call lets end the turn) |
| switches | `return`/`x =`/`var x =` a `match` with integer or string literal patterns → `switch` (constant-time dispatch: 2-3 operations against 1 per pattern) |
| tree shaking | functions, classes, globals and methods nothing reachable names removed (the host's `beforeFight`/`afterFight` kept; methods kept when the program lists them), and locals never used whose declaration has no effect |
| single-instance classes | a class whose only instance is `global G = new C(…)`, used only through `G.x`/`G.m()` and `this.x`/`this.m()`, gets static fields and methods (a field access and an `o.m()` call each cost 1 more than their static forms) |
| tuple returns | a function returning `[x, y]` (every `return`) only to destructurings returns `x` and leaves `y` in a global: 11 operations per call against 17 |
| arrays split | a local or global array literal used only as `a[0]`, `a[1]`, … (literal indexes, as in an unrolled loop) becomes one variable per element (an element access costs 1 more than a variable). Not in strict mode; `+=`, `++` on an element only when it is a number or boolean; the bitwise updates (`|=`, `&=`, `^=`, shifts) anywhere (they compute the same operator on an element and a variable). `Array<integer>` / `Array<real>` / `Array<boolean>` arrays become typed variables when every value written has exactly the element type |
| temporaries forwarded | a destructuring temporary (`var [a, b] = …`, `[a, b] = …`, struct values) copied right after into its variables gives them the values directly: `var t0 = e0, t1 = e1; x = t0; y = t1` → `x = e0; y = e1` (also from `var t = [e0, e1]; x = t[0]; …`). Values keep their order; a write a later value may read (by name or through a call) waits, from its temporary: `[a, b, c] = [b, c + a, a]` → `var t = b; b = c + a; c = a; a = t` |
| locals sunk and forwarded | `var x = literal` whose first use assigns it becomes that assignment's declaration; an untyped local read once (outside loops) takes its value there when the value only reads and nothing in between changes what it reads (no call or element/field write in between when it reads more than locals). Not for `x` when the program names `u_x` (v2–4: the Java variable masks it) |
| integer identities | `x + 0`, `0 + x`, `x - 0`, `x * 1`, `x \| 0`, `x ^ 0`, `x << 0`, … → `x` when `x` is always an integer (literals, typed integers, untyped locals only ever given integer arithmetic) |
| tidy output | after every other pass: scope blocks (`{ … }`, `if (true) { … }`, made by unrolling, `@define` and inlining) are spliced into their statement list, their variables renamed `s2`, `s3`, … where the name is visible or taken (blocks holding functions, classes, globals or lambdas stay, and one ending in `return`/`break`/`continue` only when last); parentheses around names, literals and `a[k]` go; the optimiser's locals take the name of what they hold where it is free in their function (`var band_3 = Lsx.band_3[u]`, `count_a`, `a_i`). None changes the operations |
| constants | locals initialised with a literal and never written, and `static final` scalars, replaced by their literal where an operator, condition or index reads them; arithmetic, bit operations and string concatenation on literals computed (`y * 2 + 1` costs 3, a literal 0) |

## Code size

Leek Wars compiles the main block and each function, method and anonymous function into a
Java method, limited to 65 535 bytes of bytecode: beyond it the AI is refused
(`CODE_TOO_LARGE`, farmer log code 66) and never runs. Measured on the Java generator (v4 and
v5 alike), what fits in one method:

| Construct | Fits | Refused |
|---|---|---|
| integer array literal | 5 500 elements | 6 000 |
| array of pairs `[[a, b], …]` | 1 875 | 2 000 |
| map literal | 2 000 entries | 4 000 |
| `x += k;` statements | 3 250 | 3 500 |
| `x = x > k ? x : k;` statements | 2 000 | 2 500 |
| string literal | 65 534 bytes | 65 535 |
| ternaries nested through their branches | 64 | 65 |
| functions in a program | 16 000 (634 KB of source) | no limit found |

The build estimates each method's size from these (`size.rs`: per statement, expression node,
array element, map entry and call), prints the largest, and warns from 75% of the limit.
Build-time tables are static final fields, initialised in their class's one method: past 75%
they are spread over classes `Lsx`, `Lsx2`, … of at most half the limit each. A
string literal over 65 534 bytes is an error. A `match` lowered to ternaries with more than 64
arms whose patterns are integers (enum constants, variant tags) becomes a tree of `subject < k`
tests over chains of at most 48 arms; with other patterns, more than 64 arms are an error
(optimised builds make a statement `match` a switch instead).

## Editors

The language server analyses an `.lsx` program through its LeekScript 4 lowering, with
positions in the lsx sources: diagnostics (the compiler's own errors under source `lsx`),
hover, go to definition, completion and formatting work on `.lsx` files. Go to definition
follows what the lowering removes: a variant built into an array leads to the variant, an
inlined prelude method to the prelude (written to `~/.cache/leekscript/lsx/prelude.lsx`). In VS Code, **Show
Generated LeekScript (lsx)** (editor title button) opens the v4 output beside the source, with
the usual operation lenses, and regenerates it on save. The outputs live in
`~/.cache/leekscript/lsx/`. Each build also puts its Java method sizes (warnings near the
limit) and the operation estimates of the generated functions on the lsx sources. Navigation
follows imports, properties, `@inline` functions and `@define` constants. Completion offers
other modules' exports with their import. The full list is in [lsx in the language server](lsx-lsp.md).
