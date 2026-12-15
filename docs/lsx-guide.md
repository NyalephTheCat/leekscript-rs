# lsx in practice

A short guide to writing an AI in lsx. The [reference](lsx.md) lists every feature and what
it compiles to; this page is about using them together.

## A project

```text
ai/
  main.lsx        # the entry: what the farmer's AI runs
  geo.lsx         # modules: export what others import
  plan.lsx
```

```text
lsc lsx build ai/main.lsx -o build      # build/main.v4.leek, build/main.v5.leek
```

Upload one of the outputs as a single AI file: every module and the prelude are bundled
into it. The build checks each output as the game would. It prints what the optimiser did
and the largest Java method (see [Size](#size)).

## Modules

```leekscript
// geo.lsx
export class Vec {
	integer x
	integer y
	constructor(integer x, integer y) { this.x = x; this.y = y }
	@operator("+") Vec plus(Vec o) { return new Vec(x + o.x, y + o.y) }
}
export @extension function norm1(Vec v) { return abs(v.x) + abs(v.y) }
```

```leekscript
// main.lsx
import { Vec, norm1 } from "geo"
var d = new Vec(1, 2) + new Vec(3, -4)
debug(d.norm1())
```

A module's top-level `var`s become globals, set once. Names a module keeps private are
renamed if another file uses the same name, so modules do not collide.

## Types decide what calls mean

Several features pick their meaning from a value's static type:
- operators (`a + b` on a `Vec`);
- enum methods (`s.area()` on a `Shape`);
- `?` (Option or Result);
- v5 library methods in the v4 output (`s.length()` → `length(s)`).

A type is known when it is declared (`Vec v`, `Array<Action> xs`, a return type), when a
local is only ever given values of one type, or when a `for` variable runs over typed
elements. When it is not known, the build says so:

```text
error: main.lsx:11:17: `.describe()`: the type of this value is not known (declare it, e.g. `Option x = …`)
```

The fix is a declaration, not a cast: `Plan chosen = …`, `Array<Action> actions`,
`(string s) => s.length()`.

## Value classes: types that cost nothing

A `@value` class has one field and *is* that field at run time: no object is built, a
method call is a function call (inlined when the method is one `return`), and the type
becomes the field's.

```leekscript
@value class CellSet {
	big_integer bits
	has(integer c) { return testBit(bits, c) }
	add(integer c) { bits = setBit(bits, c, true) }
	@operator("|") CellSet union(CellSet o) { return new CellSet(bits | o.bits) }
}

CellSet seen = new CellSet(0)   // big_integer seen = (0)
seen.add(c)                     // seen = setBit(seen, c, true)
if (seen.has(d)) …              // testBit(seen, d)
var both = seen | other         // big_integer both = (seen | other)
```

- A method that assigns the field changes the value: call it as a statement, on a variable,
  a field or an element (`s.add(c)` becomes `s = …`). It cannot return a value.
- Two variables never share a value: `var t = s; t.add(3)` leaves `s` as it was.
- Calls resolve by static type, as for enums: declare the type when it is not known.
- Untyped locals of the class are declared with the field's type, which matters for big
  integers: v4 computes `|`, `&`, `>>` on them correctly only when they are typed.

## Properties and packed fields

```leekscript
class Leek {
	integer life
	integer maxLife
	set life(integer v) { life = v < 0 ? 0 : v > maxLife ? maxLife : v }   // `life`: the field
	get boolean alive() { return life > 0 }
	@packed("pos", 10) integer cell      // bits 0..9 of the integer field `pos`
	@packed("pos", 6) integer mp         // bits 10..15
}

leek.life -= 30         // leek.set_life(leek.life - 30): clamped
if (leek.alive) …       // inlined: leek.life > 0
leek.mp = 4             // leek.pos = (leek.pos & -64513) | (4 << 10)

@value class Pos {      // a struct that is one integer
	@packed("v", 6) integer x
	@packed("v", 6) integer y
}
```

- A property is resolved by the static type of its receiver, like a method.
- Writing through a setter is a statement: `a = o.p = 3` is refused.
- Packed values are unsigned and must fit their bits: the setter does not mask them.

## Enums with fields, Option and Result

```leekscript
enum Action {
	Move(to), Strike(target, damage), Rest
	cost() { return match (this) { Move(to) -> to.norm1(), Strike(t, d) -> 3, Rest -> 0 } }
}

function budget(Plan p, integer tp) -> Result {
	var c = p.cost()
	if (c > tp) return Err("over by " + (c - tp))
	return Ok(c)
}

function choose(Array plans, integer tp) -> Result {
	for (var p in plans) {
		var c = budget(p, tp)?      // an Err returns from choose
	}
	…
}
```

- Variants are written bare (`Move(x)`, `Rest`). An exported enum's variants can be
  imported: `import { Action, Move } from "plan"`.
- `match` must cover every variant, or end with `_`.
- `Option` is free: `Some(x)` is `x` and `None` is `null`. The consequence is that an Option
  cannot hold `null`.
- `Result` values are small arrays.
- `?` ends a statement value (`var c = f()?`, `return g()?`, `f()?`); it cannot sit in the
  middle of an expression.

## Lists

```leekscript
var hits = [Strike("e" + i, d) for i in [1, 2] for d in [10, 25] if d > i * 10]
var labels = [a.describe() for a in chosen.actions]
var n = plans |> count
```

Where a comprehension is the first thing its statement evaluates (`var x = […]`, `return […]`,
an assignment, an `if` condition), it becomes plain loops filling the variable. Elsewhere it
stays a small function called in place (a few operations more).

## Size

Leek Wars compiles each function, method and anonymous function of an AI, and its main block,
into one Java method. A Java method holds at most 65 535 bytes of bytecode. Beyond that, the
AI is refused with `CODE_TOO_LARGE` and does not run.

The number of functions does not matter, but a single function or the main block can
overflow. It happens with large literal tables, unrolled loops and heavy inlining. The build
estimates every method's size: it prints the largest and warns from 75% of the limit:

```text
build/main.v4.leek: largest Java method `table`, about 57120 bytes of 65535 (87%)
```

Measured limits and what lsx does about them are in [the reference](lsx.md#code-size). In
short:
- keep a big table out of one function (split it, or compute it);
- keep string literals under 65 534 bytes (the build refuses longer ones);
- `match` with more than 64 arms is fine on enums and integers (lsx makes it a tree of
  comparisons), and an error otherwise in unoptimised builds.

## Checking an AI

- `lsc lsx build --no-opt` gives the program as written: compare it with the optimised one
  when a result looks wrong.
- The editor (VS Code with the LeekScript extension) shows lsx errors in place, and hover and
  go to definition work through modules, variants and prelude methods. **Show Generated
  LeekScript** opens the v4 output with its operation lenses.


### Where the operations go

`lsc lsx build main.lsx --profile` instruments every function. At the end of each turn the AI
prints one `debug` line per function called, `prof <tab> name <tab> calls <tab> inclusive <tab>
exclusive`, without the instrumentation's own cost. Mark a function `@profile` to also get its
statements: `prof-line <tab> function <tab> file:line <tab> count <tab> operations`.
