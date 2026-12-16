# LeekScript operation counting and RAM accounting

Clean-room specification written from reading the reference Java implementation (read for facts only;
nothing here is copied code). Target: a reimplementation whose operation counter matches the reference
**to the unit, at every instant**, including the exact point where the budget runs out.

## 0. Conventions

**Source roots** (all under `upstream/`):

| Prefix in citations | Path |
|---|---|
| (none) | `leekscript/src/main/java/leekscript/` — `runner/AI.java`, `runner/values/*`, `runner/classes/*`, `compiler/**` |
| `GEN` | `leek-wars-generator/src/main/java/com/leekwars/generator/` |
| `TEST` | `leekscript/src/test/java/test/` |

Citations use the bare file name (`AI.java:496`); file names are unique within each root.
`GEN` files: `EntityAI.java`, `BulbAI.java`, `Fight.java`, `FightFunctions.java`, `FieldClass.java`,
`FightClass.java`, `NetworkClass.java`, `LoadoutClass.java`, `Actions.java`, `Map.java` (maps/),
`LocalTrophyManager.java`.

**Vocabulary.**
- *Counter*: the per-AI operation total (64-bit signed).
- *Checked charge* `C(n)`: add `n` to the counter, then fail if counter ≥ limit (§1.2).
- *Unchecked charge* `U(n)`: add `n`, never fail. The overflow is detected by the next checked charge.
- *Post-charge* `P(e, n)`: evaluate `e` completely (with all its own nested charges), then `C(n)`, then
  yield the value of `e`. A post-charge with `n = 0` still performs the limit check.
- *Static cost* of an AST node: an integer computed at compile time (§2.1); never charged by the node
  itself, only by the enclosing *charge site*.
- Versions: v1…v4 are public, v5 is gated (see §6). "v2+" means version ≥ 2.

**Backends.** The reference has two code generators (Java source via `JavaWriter`, and direct JVM bytecode
via `BytecodeWriter`); its test harness requires identical operation counts from both
(`TEST/TestCommon.java:445-456`). This spec follows the Java-source generator; bytecode citations are
given where they clarify.

**Target version.** The behaviour described here is that of LeekScript `0f6156d` (2026-12-15), the
commit the official fight generator pins (generator `b53ce39`); the Java oracle of this repository is
built from it. Rules introduced since the reading that produced the citations (`14f4d10`) are marked
*(87f)* (commit `87f304f`), *(bcc)* (commit `bcc97d9`) or *(0f6)* (commit `0f6156d`: string costs
recalibrated on measured time) and were established with the oracle.

**Open (global): provenance.** The checkout is a fork that contains features absent from the historical
public game (v5, compile-time constant folding §2.6, A* "searched cell" metering §4.4, typed content checks,
etc.). Everything below describes *this* code. Where a rule is version-gated, the gate is stated.

---

## 1. Budget

### 1.1 Counter primitives

| Primitive | Semantics | Source |
|---|---|---|
| `C(n)` (int) | counter += n; then if counter ≥ limit → raise `TOO_MUCH_OPERATIONS`. The counter is **not** rolled back: it keeps the overflowing amount. | `AI.java:496-502` |
| `C(n)` (long) | saturates `n` to 2³¹−1, then as above | `AI.java:594-596` |
| `P(e, n)` | evaluates `e`, then `C(n)`, returns `e`'s value (overloads for object/long/double/boolean, all identical in effect) | `AI.java:598-625` |
| `U(n)` | counter += n, no check | `AI.java:627-629` |
| reset | counter := 0 | `AI.java:631-633` |
| `getOperations()` | returns the counter as it is at that moment (system function, static cost 1, see §2.3: the enclosing statement's own static charge is not yet included) | `AI.java:458-460`, `LeekFunctions.java:421` |

Negative `n` is possible (v5 dynamic method dispatch, §3.13) and simply decrements before checking.

### 1.2 Limit

- Default limit outside fights: 20 000 000 (`AI.java:90-92`).
- In a fight, each entity AI's limit is `cores × 1 000 000`, saturated to 2³¹−1 (`EntityAI.java:403-406`).
  It is computed at AI construction and **recomputed after all `beforeFight` hooks** (a `setLoadout` in the
  hook can change cores) (`Fight.java:216-224`).
- Comparison is `≥`: with limit L the AI may hold at most L−1 after any checked charge; reaching exactly
  L fails.
- No instruction-count limit exists (`getInstructionsCount()` always returns 0: `SystemClass.java:30-32`;
  the constructor's `instructions` argument is stored and unused, `AI.java:340-343`).
- No wall-clock limit applies to compiled LeekScript AIs (the only time-limit mentions concern polyglot AIs,
  `EntityAI.java:719`).
- **Open:** deep recursion ends the turn with a JVM `StackOverflowError` mapped to error `STACKOVERFLOW`
  (`EntityAI.java:543-550`). The depth at which this happens depends on the JVM thread stack and frame
  sizes, not on operations; it cannot be reproduced exactly.

### 1.3 Exceeding the budget

1. The failing `C(n)` raises a run-time error `TOO_MUCH_OPERATIONS` (`AI.java:528-537`, `:574-583`).
   LeekScript has no `try`/`catch` statement (`try`, `catch` are only reserved words, `LexicalParser.java:98,111`),
   so the error unwinds the whole turn.
2. **Partial execution.** Everything executed before the failing charge stays done: global variables
   written, container mutations, fight actions already performed (moves, attacks, messages). Because most
   static charges are *post*-charges (§2.2), a statement whose own charge overflows has **already fully
   executed** (e.g. `g = f()` has assigned `g`). Only these charges happen *before* the code they pay for:
   `return` (§2.3), the +1 at function/lambda entry, the +1 at the top of each loop iteration / switch case /
   foreach iteration, `break`/`continue`, and the declaration +1 of foreach loops.
3. The fight catches it (`EntityAI.java:566-567` → `handleLeekRunException`, `:749-768`):
   - logs an error `TOO_MUCH_OPERATIONS` **and** a standard "help page" message; each of these two logs
     adds `U(10 000)` (they go through the generator's own log method, which uses an unchecked charge,
     `EntityAI.java:450-451`). So the counter reported for that turn is (overflowing value + 20 000).
   - increments the `tooMuchOperations` statistic; the AI **stays valid** and runs again next turn.
4. Errors that do not end the turn never stop at the budget by themselves except through their charges.

**Quirk — swallowed overflows.** A few runtime helpers catch every exception around code that charges:
- `jsonEncode`: an overflow raised while building the JSON tree is caught, an error is logged in the AI
  console, a further `C(100)` is attempted inside its own catch-all, and `""` is returned
  (`JSONClass.java:12-39`). Execution continues with the counter above the limit; the next checked charge
  re-raises.
- `jsonDecode`: the upfront charge is outside the guard (raises normally), but overflows/OOM during parsing
  are swallowed the same way (`JSONClass.java:41-60`).

### 1.4 Turn lifecycle

- At each turn start the counter is reset (`EntityAI.java:522-525`), except at turn 1 when a `beforeFight`
  hook actually ran (§1.5).
- Static initialisation (class objects, static fields) runs once, inside the first turn or hook that the AI
  executes, after the reset, so its dynamic charges count in that turn (`EntityAI.java:527-530`, `:704-707`).
- The whole main program is executed every turn. Global declarations initialise only once (§2.3).
- After the turn (normal end or caught error), the fight records the counter (`Fight.java:419-427`).

### 1.5 Hooks (`beforeFight`, `afterFight`)

Source: `EntityAI.java:240-247`, `:688-745`; `Fight.java:216`, `:260`, `:371-389`.

| Hook | Limit during hook | Counter at hook start | Afterwards |
|---|---|---|---|
| `beforeFight` | the entity's current turn limit (cores × 1M at that time) | reset to 0 | the limit is restored; **the counter is not reset at turn 1** — turn 1 continues from what the hook consumed (also when the hook ended with an error). A hook that did not actually run does not carry over. |
| `afterFight` | current limit + 1 000 000 (saturated to 2³¹−1) | reset to 0 | limit restored |

- Hooks run for every valid AI that defines them, in initial turn order, dead entities included.
- Fight actions (`useWeapon`, `moveToward`, …) are refused during hooks; each refusal logs a warning
  (`U(10 000)`, `EntityAI.java:230-238`).
- Hook consumption is not recorded separately: `beforeFight` operations appear inside turn 1's reported
  total; `afterFight` operations are never reported.

### 1.6 Summons (bulbs) and plant awakenings

Source: `BulbAI.java:36-73`, `Fight.java:466-479`.
- A summon's AI is a closure of its summoner's program; it charges the **summoner's** counter against the
  summoner's limit. During the summon's own turn the summoner's counter is *not* reset (it continues from
  where the summoner's last turn ended), so a summoner that exhausted its budget makes its summons fail.
- A plant awakening (mid-turn of another entity) temporarily resets the summoner's counter to 0, runs, then
  sets it back to (previous value + amount spent), unchecked.
- **Open:** the per-turn total recorded for a summon's turn is the summon object's own counter (which the
  closure never charges), so summon spending seems to be absent from the `ops` report; the production
  statistics manager is not in the repository (the local one attributes summon totals to the summoner,
  `LocalTrophyManager.java:97-102`).

### 1.7 Reporting (`ops` in fight logs)

- After each turn the fight adds the AI's counter value to the entity's running total and to the statistics
  manager (`Fight.java:425-427`).
- The fight JSON has a top-level object `ops` mapping entity fight-id (as string) → summed operations over all
  its turns (`Actions.java:61-84`, filled at fight end `Fight.java:266`).
- The reported value is the raw counter: it includes unchecked charges and the +20 000 error-log charges of
  an overflowing turn (§1.3).

### 1.8 Error-log charges

| Path | Charge | Source |
|---|---|---|
| Runtime errors raised inside the language runtime (out-of-bounds read, wrong argument, division by zero in v1, unknown field, not iterable, …) | `C(10 000)` **before** the message is logged (an overflow here prevents the log) | `AI.java:73`, `:1062-1063` |
| Logs emitted by the fight layer (end-of-turn error reports, warnings from fight functions using the generator's string-array log method, denied hook actions) | `U(10 000)` | `EntityAI.java:446-455` |

**Rule for reimplementers:** which of the two applies is decided by the Java static overload, i.e. by the
call site. Runtime library code (leekscript package) always uses the checked one; fight-function code uses
the unchecked one when it passes a string array and the checked one when it passes an object array
(e.g. `moveToward(null)` warning, `FightClass.java:577-580`). **Open:** each fight function that logs must be
classified individually.

---

## 2. Static charges

### 2.1 Model

1. During analysis every expression node gets a static cost computed bottom-up from its children
   (`Expression.java:32`, `:197-199`). Instructions and blocks themselves have cost 0
   (`LeekInstruction.java:33-35`, `AbstractLeekBlock.java:423-425`).
2. Nodes never charge themselves. Charges are emitted only at *charge sites* (statements, conditions,
   loop headers, short-circuit operators, ternary branches, function entries…), each charging the
   aggregated static cost of the sub-tree it guards.
3. Consequently, within one statement, run-time (dynamic) charges of everything evaluated inside the
   statement — callee bodies, container accesses, library helpers — happen **before** the statement's
   static post-charge.

### 2.2 Expressions — static cost

Cost of a node = sum of its children's costs + the increment below, unless stated otherwise.
Operator rules: `LeekExpression.java:1823-1845`; constants: `LeekValueType.java:30-35`.

| Construct | Increment | Notes / source |
|---|---|---|
| number, string, boolean, `null` literal, `-5` (negative literal), `∞`, `π` | 0 | `TEST/TestNumber.java:401-450` |
| local/global/argument variable read, static field read, class name, `this` | 0 | |
| implicit field read/write inside a method (`x` meaning `this.x`) | +1 | `LeekVariable.java:343-345` |
| member access `o.f`, `this.f`, `o?.f`, `x.class` | +1 | `LeekObjectAccess.java:137` |
| member access whose receiver is a class name (`C.f`, static field) | +0 (the +1 is removed) | `LeekObjectAccess.java:180-184` |
| index access `a[i]`, slice `a[i:j:k]` | +0 (the access is charged dynamically, §3.2) | `LeekArrayAccess.java:178-207` |
| parenthesis; internal non-null element wrapper | +0 | `LeekParenthesis.java:91`, `NonNullElement.java:22` |
| `+ - << >> >>> & \| ^ xor`, comparisons `< <= > >= == != === !==`, unary `-`, `!`, `~`, `++`/`--` (pre/post), `=`, `+= -=`, bitwise compound assigns, `??=`, `in`, `not in`, `instanceof`, `as`, postfix `!!`, `??` | +1 | |
| `*`, `*=` | +2 | MUL_COST |
| `/`, `/=`, `\` (int div), `\=`, `%`, `%=` | +5 | DIV/MOD_COST |
| `**`, `**=` (and v1 `^=`, which means power-assign in v1) | +7 | POW_COST |
| `@x` (reference), `new` operator node | +0 | the construction is charged at run time (§2.4) |
| `a && b`, `a \|\| b` (also `and`/`or`) | node cost = **0**; charges are internal: `P(a, cost(a)+1)`, then — only if `b` is evaluated — `P(b, cost(b))` (omitted when cost(b)=0) | `LeekExpression.java:1838-1839`, writer `:979-1015`, bytecode `:1309-1315` |
| `a ?: b` (elvis) | node cost = cost(a) + 1; `b` is wrapped `P(b, cost(b))` and charged only if evaluated | `LeekExpression.java:1840-1842`, `:1852-1867` |
| `a ?? b` | +1, and cost(b) is included **unconditionally** (charged even when `b` is skipped) | falls in the default case |
| ternary `c ? x : y` | node cost = 1 + cost(c) + (cost(x) if cost(x) = cost(y)). If the branch costs differ, each branch with non-zero cost is wrapped `P(branch, cost(branch))` and charged only when taken | `LeekTernaire.java:380-405`, `:205-219`, `:424-426` |
| array literal `[e1, …]` (v4+ Array) | Σ (2 + cost(eᵢ)) | `LeekArray.java:78-83` |
| legacy array literal (v1-3), list form | Σ (2 + cost(eᵢ)); key/value form Σ (2 + cost(k) + cost(v)) | `LegacyLeekArray.java:102-120` |
| map literal `[k: v, …]` | Σ (2 + cost(k) + cost(v)) | `LeekMap.java:116-125` |
| set literal `<…>` | Σ (2 + cost(e)); a range element `a..b` adds 2 + cost(a) + 2 + cost(b) | `LeekSet.java:104-112` |
| interval `[a..b]` | 2 + cost(a) + cost(b) | `LeekInterval.java:75-82` |
| object literal `{k: v, …}` | Σ cost(v) | `LeekObject.java:114-117` |
| `match (s) { … }` (v5) | cost(s) + Σ over every pattern value (1 + cost(value)) — all patterns, regardless of which matches; each result expression is wrapped `P(r, cost(r))` and charged only if selected | `LeekMatch.java:93-104`, `:222-229` |
| string interpolation `"a${x}b"` (v5) | desugared at lexing into `("a" + (x) + "b")`; costs as that concatenation | `LexicalParser.java:609-627` |
| anonymous function / arrow expression | 0 (creating the closure is free) | `AnonymousFunctionBlock.java:229-231` |
| function call | see §2.4 | |

**v5 free negation:** when a condition (of `if`, `while`, `do…while`, `for`, ternary) is directly a `!`
node, that node's +1 is removed (`LeekExpression.java:46-55`; applied in `ConditionalBloc.java:89`,
`WhileBlock.java:118`, `DoWhileBlock.java:161`, `ForBlock.java:83`, `LeekTernaire.java:383`). Only the
top-level `!` is affected.

### 2.3 Statements — charge sites and timing

| Statement | Charge(s) | Timing | Source |
|---|---|---|---|
| expression statement `e;` | `P(e, cost(e))` if cost(e) > 0, else nothing (no check) | after `e` | `LeekExpressionInstruction.java:52-92` |
| expression statement that is *only* a literal, variable, member access, index access or lambda, and is not the program's last instruction | **not emitted at all**: not evaluated, no static charge, no dynamic access charge, no out-of-bounds error | — | `LeekExpressionInstruction.java:60-63`, bytecode `:101-103` |
| expression statement that is an eliminable call (§2.6) | nothing | — | `:64-71` |
| last instruction of the main program (its value is the program result) | `P(e, cost(e))` if > 0 | after | `LeekExpressionInstruction.java:115-123` |
| `var x = e` / typed `T x = e` (v2+, not captured) | `P(e, 1 + cost(e))`; without initialiser `C(1)` | after | `LeekVariableDeclarationInstruction.java:205-226` |
| same, variable captured by a closure (v2+) | a box is created with the value: `C(1)` (box), then `C(cost(e))` if cost(e) > 0 | after `e` | `:149-158`, `Box.java:29-45`, `Wrapper.java:15-23` |
| same, captured, value is a lambda | `C(1)` (box), lambda free | | `:131-134` |
| same, captured, value `@y` | `C(cost(y))` (no box) when `y` is an assignable non-global; else `C(1)` then `C(cost(y))` | | `:135-146` |
| v1 local declaration | box: `C(1)`, then `C(cost(e))` if > 0; if `e` is an assignable expression its value is first cloned (§3.3) | | `:166-202` |
| `global g = e` | **first execution only**: v2+ `P(e, cost(e))` (if > 0) then `C(1)`; v1 box `C(1)` then `C(cost(e))`. Later executions: nothing. | after | `LeekGlobalDeclarationInstruction.java:103-132` |
| `return e` | `C(cost(e))` if > 0 | **before** evaluating `e` | `LeekReturnInstruction.java:169-172` |
| `return` without value | nothing | | |
| `if (c) … else if (d) … else …` | each tested condition: `P(c, cost(c) + 1)`; the +1 is added to the condition's cost (after v5 free negation) | after `c`, before the branch | `ConditionalBloc.java:88-90`, `:286-299` |
| `if` whose condition folds to a constant (§2.6) | nothing; dead branch not emitted | | `ConditionalBloc.java:286-290` |
| `while (c) body` | every test: `P(c, cost(c))` (always emitted, even when cost is 0 → still a check); each iteration: `C(1)` at body start | | `WhileBlock.java:41-58` |
| `do body while (c)` | each iteration: `C(1)` at body start; each test `P(c, cost(c))` | | `DoWhileBlock.java:59-80` |
| `for (init; c; inc) body` | `init` as its own statement (declaration rules); every test `P(c, cost(c))`; each iteration `C(1)` at body start; after each iteration `P(inc, cost(inc))` (always emitted) | | `ForBlock.java:98-139` |
| `for (v in coll)` | once: `P(coll, cost(coll))`; if not iterable (v2+): runtime error `C(10 000)` and loop skipped; once: declaration `C(1)` (also when `v` is an existing variable); per element: `C(1)`; v1 non-`@` value: one more `C(1)` per element | per-element charges before the body | `ForeachBlock.java:190-240` |
| `for (k : v in coll)` | once: `P(coll, cost(coll))`; once: `C(1)` for each of `k`, `v` that is a *declaration* (0 for existing variables); per element: `C(1)`; v1 only: +1 per element for the key unless `@k` (and not captured), +1 for the value unless `@v` | | `ForeachKeyBlock.java:191-280` |
| `break`, `continue` | `C(1)` | before jumping | `LeekBreakInstruction.java:25-28`, `LeekContinueInstruction.java:25-28` |
| `switch (s)` | see §2.5 | | `SwitchBlock.java` |
| function / class / include declarations | nothing at the declaration site | | |

Iteration over containers itself (`iterator`, `hasNext`, index fetch) has no charge (`AI.java:2304-2390`).

Worked checks from the reference tests (`TEST/TestOperations.java:24-86`):
`var a = 3 while (a != 0) { a-- } return 1` → 11 (decl 1, four tests × 1, three iterations × (1 + 1));
`(1+1) or (2+2)` → 2; `(1+1) and (2+2)` → 3; `var x = 3 x **= 2` → 8; foreach over 100 elements measured
between two `getOperations()` → 103 (value form) / 104 (key form) (`TEST/TestOperations.java:93-99`).

### 2.4 Calls, functions, methods, classes

**Call expression static cost** (`LeekFunctionCall.java:1189-1238`): cost(callee expression) + Σ cost(args),
plus:

| Callee | Extra static | Run-time charges | Source |
|---|---|---|---|
| system / fight function by name | + declared fixed cost (if > 0) | the function's dynamic charges | `LeekFunctionCall.java:1702-1707` |
| v5 method on a statically typed built-in value (`a.push(x)`, `s.length()`) | + declared cost − 1 (replacing the member access +1 ⇒ same total as the free form) | dynamic charges | `:1507-1513`, `TEST/TestMethods.java:260-270` |
| v5 namespace function `Math.sqrt(x)` | −1 (cancels the access) + declared cost via the system-function rule | | `:1519-1528` |
| v5 method on an `any` receiver resolving at run time to a built-in | +1 (member access) statically; at run time `C(declared − 1)` before the call | | `AI.java:4160-4163` |
| user function by name `f(…)` | +0 | callee entry (below) | |
| closure / function value `v(…)` | +0 | callee entry (below); a *system* function used as a value charges `C(declared)` on entry instead | `JavaWriter.java:1062-1070`, `GenericFunctions.java:126` |
| static method `C.m(…)` resolved statically | +1 (and the `C.` access is 0) | method body only | `:1583-1586` |
| method `o.m(…)` / `this.m(…)` | +1 (member access) | method body only — **no entry charge** | `TEST/TestClass.java:384-387` |
| implicit method `m(…)` inside a class | +0 | body only | |
| `super(…)` constructor call; `new Ns.C(…)` (module namespace) | +1 | | `:1445`, `:1487` |
| `new C(…)` / `C(…)` on a user class | +0 | `C(1)` before instantiation (class run), then field defaults, then constructor body (no entry charge) | `ClassLeekValue.java:562-630` |
| `new Array`, `new Map`, `new Object`, … (built-in classes) | +0 | none (no `C(1)`) | `ClassLeekValue.java:564-583` |
| v5 `new Array(n[, v])` (LeekScript `7872cfc`) | +0 | as `fill`: `C(max(0, n))` once the array is built (`U(1)` more through a class value, `var C = Array; new C(3)`) | oracle |
| dynamic static call through a class value | | `C(1)` | `ClassLeekValue.java:516-534` |
| `obj["name"](…)` on objects | | `C(1)` | `LeekValueManager.java:178-183` |
| `getSourceLine()`, `getSourceFile()` called by name | + declared 1; replaced by a literal at compile time | none; called through a value: `C(1)` wrapper + `C(100)` | `LeekFunctionCall.java:600-610`, `SystemClass.java:82-90`, `TEST/TestSystem.java:26-50` |

**User function entry** (named functions, `FunctionBlock.java:640-725`), in this order:
1. Parameters received: v2+ plain parameter: free. Captured parameter: box `C(1)`. v1: every parameter is
   boxed `C(1)` and, unless declared `@`, its value is first cloned (§3.3). A v1 `@` parameter whose argument
   is already a box costs nothing.
2. Each parameter not supplied by the caller: its default expression is evaluated, then `C(cost(default))`
   (emitted even when 0); captured: box `C(1)` first.
3. `C(1)`.
4. Body.

**Lambdas / anonymous functions** (`AnonymousFunctionBlock.java:140-170`): per parameter: captured → box
`C(1)`; v1 non-captured → box `C(1)` (no clone); v2+ → free. Then `C(1)`, then body.

**Methods and constructors** (`ClassDeclarationInstruction.java:887-950`, `:1007-1011`): no entry charge;
missing parameters with defaults: evaluated, `C(cost(default))`, boxed with `C(1)` + cost if captured.

**Instance creation** (`ClassDeclarationInstruction.java:796-829`): instance field initialisers are evaluated
without any static charge (only their dynamic charges); see §5 for RAM. Static field initialisers likewise
(`:1306-1330`); each static field is stored in a box created with a value → `C(1)` per static field at class
initialisation (`ObjectVariableValue.java:23`, `Box.java:29-31`).

**Worked checks** (`TEST/TestClass.java:384-387`): `class T { f(p) { if (p) { return 1 } return 0 } } return new T().f(1)`
→ 3 (return pre-charge 1 for `.f`, `C(1)` for the instantiation, `if` 1); static `T.f(1)` → 2;
`class T { x = 0 constructor(p, q = 0, r = 0) { if (p) { x = 1 } } } return new T(1).x` → 5.

### 2.5 `switch`

Source: `SwitchBlock.java:161-181`, strategy selection `:240-300`, emitters `:327-501`. Three code shapes
exist; the shape (hence the cost) depends on static types:

- **Constant dispatch** is possible when every non-default label of every case is a constant of one kind —
  all integer literals (possibly `-(lit)`, within 32-bit range) or all string literals — there is at most one
  `default`, no duplicate labels, and at least one label (`:240-300`).
  - *Direct* (subject statically `integer` with int labels, or `string` with string labels): evaluate
    subject; `C(cost(s))` if > 0; `C(1)`; jump; entering a case body `C(1)`. (`:327-366`)
  - *Guarded* (subject of another, non-primitive type such as `any`): evaluate subject; `C(cost(s))` if > 0;
    if the value's run-time type matches the label kind: `C(1)` and jump; otherwise fall back to the
    comparison chain below. (`:381-428`)
  - If the subject is statically `integer`/`string`/`real`/`boolean`/`null` but not the labels' kind, no
    constant dispatch.
- **Comparison chain** otherwise: evaluate subject; `C(cost(s))` if > 0; then for each non-default case in
  order, until one matches: `P(test, Σ_values (1 + cost(value)))` where the test is the loose equality
  (`eq`) of the subject with each label, ORed (all labels of the case are paid even if an early one matches);
  then jump. (`:430-482`) Loose equality can add dynamic string charges (§3.2).
- Every case body that execution enters (including by fall-through) charges `C(1)` at its start
  (`:489-501`).

Example: `var x = 8 switch (x) { case 1: … case 8: return 1 } return 0` → 3 (`TEST/TestSwitchOpt.java:116`).

### 2.6 Compile-time folding that removes charges

Source: `ConstantFolder.java` (whole file), `LeekFunctionCall.java:555-591`.

1. **Compile-time constants.** A `static final` field whose initialiser is directly a scalar literal
   (number, string, boolean, null, negative number) is inlined; reading it costs 0 (it already did).
2. **Constant conditions (all versions).** An `if`/`else if` condition built only from such literals/fields
   with `!`, `&&`, `||` (short-circuit aware: a dominant left operand decides even if the right is not
   constant; strings are never folded; number truthiness = non-zero) is emitted without any charge, and the
   dead branch disappears. Loops are not folded (their condition is still charged).
   `TEST/TestConstantFolding.java:70-86`, `TEST/TestOperations.java:74`.
3. **Eliminated calls (v2+ only).** A call by name to a global user function (not redefined, statically
   resolved) whose body classifies as EMPTY or CONSTANT, with every argument a plain literal / local /
   argument / global / engine constant / readable static field of static cost 0 and a safe conversion to
   the parameter type, is removed: no evaluation, no entry `C(1)`; in expression position it is replaced by
   the literal (CONSTANT) or the return type's default (EMPTY). Statically resolved static methods are
   eliminated the same way but **only in statement position**.
   - EMPTY: every instruction is dead after folding (blank, or `if` with a folded-false condition, or an
     `if`/`else` whose bodies are dead), optionally ending in a bare `return` (only if the return type is
     `any`) or a guard `if (<const true>) return`. CONSTANT: reduces to a single `return <literal>` (literal
     or foldable static field) safely convertible to the return type. All parameter defaults must be
     literals.
   - `TEST/TestConstantFolding.java:113-344`: v2+ `function foo() {} foo() return 1` → 0, v1 → 1;
     `function two() { return 2 } return two() + 1` → 1.

---

## 3. Dynamic charges

All charges below are applied inside run-time helpers, at the position in the helper stated. "n" is the
container's current size (Java `size()`), string lengths are **UTF-16 code units** (Java `String.length()`).
Integer divisions truncate toward zero; `(int)` casts of doubles truncate (NaN → 0).

### 3.1 Boxes

Creating a box *with a value* costs `C(1)` (`Box.java:29-31`); with an explicit extra cost the extra
`C(k)` follows (`Box.java:41-44`). Creating an empty box is free (`Box.java:24-27`). Boxes are created for:
v1 variables and parameters, captured variables, v1 globals, foreach loop variables (v1/captured),
**every legacy-array element** (§3.7), **every field of a `{…}`/`Object` value** (§3.10) and every static field
(`ObjectVariableValue.java:23`).

### 3.2 Operators and core runtime helpers

| Operation | Charge | Source |
|---|---|---|
| Array element read (v4 `Array`), any key form | `U(1)`; out of range → runtime error `C(10 000)` | `ArrayLeekValue.java:468-529` |
| Array element write `a[i] = v`, `a[i]++`, `a[i] op= v` | `U(2)`; out of range → error `C(10 000)` (non-strict) or fatal `ARRAY_OUT_OF_BOUND` (strict) | `ArrayLeekValue.java:204-400` |
| Map read `m[k]` (and `mapGet(m,k)`) | `U(2)` | `MapLeekValue.java:140-143` |
| Map write `m[k] = v`, `m[k] op= v` | `U(3)` | `MapLeekValue.java:96-100`, `:186-321` |
| Legacy array read/write | §3.7 | |
| String index `s[i]` | `C(1)` | `AI.java:3840-3846` |
| Dynamic `[]` on objects / class values / instances | `C(1)` | `AI.java:3725-3735` |
| String slice `s[a:b:k]` | `C(1 + resultLength)` | `AI.java:3848-3877` |
| Array slice `a[a:b:k]` | `C(1 + resultLength)` | `ArrayLeekValue.java:823-851` |
| `+` when either operand is a string | each non-string operand converted (§ conversions), then `C(len(left) + len(right))` | `AI.java:1701-1707` |
| `+` array + non-array (v4) | `C(2n)` | `AI.java:1716-1719` |
| `+` array + array (v4) | two `pushAll` into a new array: `C(1 + n₁)` then `C(1 + n₂)` | `ArrayLeekValue.java:1074-1079` |
| `+` legacy + legacy / legacy + x / x + legacy | `C(2(n₁+n₂))` / `C(2n)` / `C(2n)`, plus element creation costs | `AI.java:1734-1752` |
| `+` map + map | `C(3(n₁+n₂))` | `MapLeekValue.java:521-526` |
| `+` set + set / set + x | `C(2(n₁+n₂))` / `C(2n)` | `SetLeekValue.java:246-250`, `AI.java:1761-1764` |
| `+=` on array/map/set/legacy (in-place helper: plain locals in all versions, every target in v5; see §6) | array: `pushAll` `C(1 + n₂)` or `push` (free); map: `C(1 + 3n₂)`; set: `C(1 + n₂)` or `setPut` (free); legacy: per element create costs | `AI.java:1906-1920`, `ArrayLeekValue.java:429-436`, `MapLeekValue.java:154-160`, `SetLeekValue.java:223-237`, `LegacyArrayLeekValue.java:532-547` |
| Conversion number → string (`Long`) | `C(3)` | `AI.java:2113-2118` |
| Conversion real → string | `U(3)` | `AI.java:2153-2154` |
| Conversion string → number (`integer`, `real`, `longint`, `number` coercions) | `C(len)` unless the string is `"true"`, `"false"` or empty | `AI.java:1385-1530` |
| Loose equality `eq` (v1-3 `==`, `!=`, switch chains, legacy `inArray`) | string vs string: `C(min(len₁, len₂))`; number vs non-trivial string: `C(len)`; array vs array: see container `eq` | `AI.java:1125-1240` |
| Strict equality (v4+ `==`, `===`, `search`, `inArray`) | free for same-kind primitives, except two strings *(87f)*: two distinct string objects of the same length cost `C(⌊len / 64⌋)` (nothing below 64, nothing for the same object — literals of equal text are one object); containers of equal kind go through `eq` | `AI.java:1252-1273` |
| Big integer against big integer *(87f)*: `==`, `!=`, `eq`, `<`, `<=`, `>`, `>=` | `C(⌊min(bitsA, bitsB) / 512⌋)` (nothing below 512 bits); a non-big integer operand of an ordering is first converted (creation `C(16)`) | |
| Java equality (`search(a, v, from)`, `arrayRemoveAll`, `mapRemoveAll`, `mapContains` before v5; legacy key lookups) *(87f)* | identity is free; two strings `U(⌊len / 64⌋)` when distinct and of the same length; two big integers `U(⌊min bits / 512⌋)` | |
| Ordering `< <= > >=` | free for numbers; operands converted with `real()` otherwise (string → `C(len)`) | `AI.java:1279-1328` |
| Container equality: array | `C(1)`; if sizes equal and non-zero `C(n)`; elements compared with `eq` | `ArrayLeekValue.java:1117-1132` |
| Container equality: map | `C(1)`; if sizes equal and non-zero `C(2n)`; then each lookup in the other map `U(2)` | `MapLeekValue.java:596-612` |
| Container equality: set | `C(1)`; then `C(2n)` | `SetLeekValue.java:117-131` |
| Container equality: legacy | `C(1)`; then `C(n)` | `LegacyArrayLeekValue.java:1739-1750` |
| `instanceof` | `C(2)` (+ error `C(10 000)` if the right side is not a class) | `AI.java:4404-4416` |
| `in` on array (v4) | as `search` (§3.4) | `ArrayLeekValue.java:566-568` |
| `in` on map / set | free (hash lookup) | `MapLeekValue.java:432-434`, `SetLeekValue.java:201-203` |
| `in` on interval | `C(1)` | `IntegerIntervalLeekValue.java:168-174`, `RealIntervalLeekValue.java:151-152` |
| `in` on legacy array | as legacy `search` | `LegacyArrayLeekValue.java:743-745` |
| `in` on `{}` object / class instance | `C(1)` | `ObjectLeekValue.java:75-80`, `AI.java:4431-4437` |
| `in` on anything else | `C(1)` + error `C(10 000)` | `AI.java:4441-4443` |
| Set literal range element `a..b` | `C(1)` + `C(1)` per inserted integer | `AI.java:3948-3960` |
| Interval literal, array/map/set literal construction | free (only RAM) | |
| Legacy array literal | §3.7 | |
| Object literal | `C(1)` per field (field boxes) | `ObjectLeekValue.java:41-46`, `:62-65` |
| Container → string (string conversion, `debug`, concatenation) | array/map/legacy/object: `C(1 + 2n)` + each element's conversion; set: `C(1)` + elements; interval `C(1)`; elements are rendered in "export" form (strings quoted, integers `C(3)`, reals `U(3)`). *(87f)* The text of each array, map, set, legacy array, object and class instance (without a `string()` method) is a built string: once complete, `C(⌊length / 64⌋)` (nothing below 64), nested containers first; `join` likewise on its result. An empty map (`[:]`) is not built | `ArrayLeekValue.java:1092-1112`, `MapLeekValue.java:547-560`, `SetLeekValue.java:151-171`, `LegacyArrayLeekValue.java:1669-1672`, `ObjectLeekValue.java:502-515`, `IntegerIntervalLeekValue.java:93-94` |

### 3.3 Cloning (`clone()`, v1 value semantics, typed copies)

Source: `LeekOperations.java:48-100`. Primitives (numbers, booleans, strings, null) are free. One level of
copy (deeper levels recurse into elements):

| Value | Charge |
|---|---|
| legacy array | `C(1 + 2n)` then the copy is built element by element (§3.7 creation costs) |
| array | `C(1 + n)` |
| map | `C(1 + n)` |
| set | `C(1 + n)` |
| `{}` object | `C(1)`, then the copy constructor `C(fieldCount)` + one box per field `C(1)` each |
| class instance | `C(1 + fieldCount)` |

`TEST/TestOperations.java:107-110`: cloning a 100-element set costs 101.

### 3.4 Arrays (v4+ `Array`)

Charges inside the helper, at its start unless noted. "found at i" = 0-based position of the first match.

| Function | Charge |
|---|---|
| `push`, `pushNoClone`, `pop` | none (RAM only) |
| `pushAll(a, b)` | `C(1 + n_b)` (after the RAM increase) |
| `unshift` | `C(1 + n)` (after RAM increase) |
| `insert(a, v, pos)` | `C(1 + max(0, n − pos'))` where pos' is pos after adding n if negative |
| `remove(a, i)` | `C(1 + max(0, n − i − 1))` |
| `shift` | `C(1 + n)` |
| `removeElement` | `C(1 + n)` |
| `arrayRemoveAll` | `C(1 + n)` |
| `reverse` | `C(1 + n)` |
| `fill(a, v[, size])` | `C(max(0, size))` — **no +1** (overload quirk) |
| `join(a, sep)` | `C(1 + 2n)` + per-element string conversion |
| `sort(a[, order])`, `shuffle`, `arraySort(a[, f])` | `C(1 + trunc(5 · n · ln n))` (n = 0 → 1); comparisons of the built-in order are free; with a user comparator each comparison is a user-function call (entry `C(1)` + body). `shuffle` also consumes one fight RNG draw. |
| `search(a, v)` | `U(1)`, then `C(i)` if found at i, else `C(n)` (strict equality, free) |
| `search(a, v, from)` | `U(1)`, then `C(i)` (absolute index) if found, else `C(n)` |
| `inArray(a, v)` | `U(1)`, then `C(i)` / `C(n)` |
| `arrayFind`, `arraySome`, `arrayEvery` | `U(1)`; after the deciding callback: `C(i)`; else `C(n)` after the loop; plus callbacks |
| `arrayMap`, `arrayFilter`, `arrayFoldLeft`, `arrayFoldRight`, `arrayPartition` | `C(1 + 2n)` + callbacks |
| `arrayIter` | `C(1 + n)` + callbacks |
| `sum`, `average`, `arrayMin`, `arrayMax` | `C(1 + 2n)` (+ conversions inside `real()`) |
| `arraySlice` | `C(1 + resultSize)` |
| `arrayFlatten(a, d)` | `C(1 + 2·size)` for the array and for every nested array that is flattened (recursive) |
| `arrayConcat` | as `+` array + array |
| `arrayFrequencies`, `arrayChunk`, `arrayUnique` | `C(3n)` |
| `arrayRotate` | `C(1 + n)` |
| `arrayRandom(a, k)` | `C(5 + n)` then an internal shuffle `C(1 + trunc(5·n·ln n))` (one RNG draw) |
| `arrayToSet` | `C(1 + 2n)` |
| `arrayGet`, `count`, `isEmpty`, `arrayClear` | none |

*(87f)* `search(a, v, from)`: `from` is clamped to `[0, size]` before any narrowing (a start of 2³² is past
the end); before v5 the elements are compared with Java equality (§3.2), in v5 with `==`. `arrayRemoveAll`
likewise. `arrayUnique` uses a plain Java set (no key charge); `arrayFrequencies` pays one key lookup
per element (§3.5).

Callback calls pass (value, index, array) and pay the callee's entry and body. Source: `ArrayLeekValue.java:405-1132`.

**Sorting comparisons (Open for exactness):** with a user comparator, the number and order of comparator
calls is that of Java's `Collections.sort` (TimSort: binary insertion sort below 32 elements, runs,
galloping). A reimplementation must reproduce that algorithm exactly to match counts. An inconsistent
comparator may make Java raise "Comparison method violates its general contract!", which ends the turn
(`EntityAI.java:590-596`).

**Open:** `ln` must match Java's `Math.log` bit-for-bit for the truncation to agree at integer boundaries.

### 3.5 Maps

Source: `MapLeekValue.java:117-612`.

| Function | Charge |
|---|---|
| `mapPut`, `set` | `U(3)` |
| `mapGet(m, k)` | `U(2)`; `mapGet(m, k, default)` free |
| `mapPutAll(m, o)` | `C(1 + 3·n_o)` |
| `mapKeys`, `mapValues` | `C(1 + n)` |
| `mapKeySet` | `C(1 + 2n)` |
| `mapMap`, `mapFold`, `mapFilter`, `mapSum`, `mapAverage`, `mapMin`, `mapMax` | `C(1 + 3n)` (+ callbacks) |
| `mapIter` | `C(1 + 2n)` + callbacks |
| `mapSearch` | `U(1)`, then `C(2i)` if found at insertion position i, else `C(2n)` |
| `mapEvery`, `mapSome` | `U(1)`, then `C(2i)` / `C(2n)` + callbacks |
| `mapRemoveAll`, `mapReplaceAll`, `mapFill`, `mapContains` | `C(1 + 2n)` |
| `mapMerge(a, b)` | `C(3(n_a + n_b))` |
| `mapRemove`, `mapContainsKey`, `mapClear`, `mapSize`, `mapIsEmpty`, `mapReplace` | none |

Iteration order is insertion order; key identity follows Java equality (integer 1 and real 1.0 are distinct keys).

**Key lookups *(87f)*.** Every lookup of a key in a map's hash table — reads `m[k]`, `mapGet`, writes,
compound writes, `k in m`, `mapContainsKey`, `mapPut`, `mapRemove`, `mapReplace`, map literals, copies
(`clone`, `mapMerge`'s copy of its first map, `getMessages`), `mapPutAll`, the `putIfAbsent` of `m + n`,
`m += n` and `mapMerge` (one lookup per key of the second map), `arrayFrequencies` — costs
`U(⌊length / 64⌋)` for a string key and `U(⌊bits / 512⌋)` for a big integer key (nothing for other keys).
Iterating does not look keys up: `mapRemoveAll` removes while iterating (no charge), `mapContains` compares
values with Java equality (§3.2). `m1 == m2` looks each key of `m1` up in `m2` once (a second lookup only
for a null value).

### 3.6 Sets

Source: `SetLeekValue.java:117-400`.

| Function | Charge |
|---|---|
| `setPut`, `setRemove`, `setContains`, `setClear`, `setSize`, `setIsEmpty` | none |
| `setPutAll(s, t)` | `C(1 + n_t)` |
| `setIsSubsetOf(s, t)` | `C(2·n_s)` |
| `setUnion`, `setIntersection`, `setDifference` | `C(2(n_s + n_t))` |
| `setDisjunction` | `C(4(n_s + n_t))` |
| `setFilter`, `setFold`, `setSum`, `setAverage`, `setMin`, `setMax` | `C(1 + 3n)` (+ callbacks) |
| `setIter` | `C(1 + 2n)` (+ callbacks) |
| `setToMap` (v5) | `C(1 + 5n)` (oracle) |
| `setToArray` (v4 and v1-3 variants) | `C(2n)` |
| `setEvery`, `setSome` | `U(1)`, then `C(2i)` / `C(2n)` |

*(87f)* Adding, finding or removing an element pays the key lookup of §3.5 (`setPut`, `in`, `setContains`,
`setRemove`, literals, copies, unions). `setIntersection(a, b)`: a copy of `a` (each element looked up) then
each element looked up in `b`. `setDifference(a, b)`: a copy of `a`, then Java's `removeAll`: when the copy
is larger than `b`, each element of `b` is looked up (removed from the copy), otherwise each element of the
copy is looked up in `b`. `setDisjunction`: each element looked up in the other set, the kept ones added.

### 3.7 Legacy arrays (v1-v3 `array`)

Source: `LegacyArrayLeekValue.java`. These are ordered hash tables built from boxed elements.

| Primitive | Charge | Source |
|---|---|---|
| element lookup (every read, every write, `getOrCreate`) | `U(2)` | `:1619-1624` |
| element creation (write to a new key, push, literal element, copy) | RAM +12 first (may raise OOM); grow table if needed (free); size += 1; element box `C(1)`; then `U(2 + ⌊⌊√size⌋ / 3⌋)` with size *after* the increment | `:1537-1569` |
| table pre-sizing (literal with ≥ 1 value, copy of a non-empty array) | `U(max(8, k) / 5)` where k = number of literal values (key+value counted separately in key/value literals) or the copied size | `:327-345`, `:350-368`, `:608-614` |
| re-indexing after `unshift`/`insert`/removal | `U(size)` | `:1488-1492` |
| v1: writes and pushes clone the stored value first (§3.3) | | `:371-378`, `:1075-1080` |

Library functions on legacy arrays: `remove` `C(1 + max(0, n − i − 1))`; `removeKey`, `reverse`, `assocReverse`,
`removeElement`, `unshift`, `shift`, `arrayIter` `C(1 + n)`; `join`, `arrayMin`, `arrayMax`, `sum`, `average`,
`arrayMap_v1_3`, `arrayFilter_v1_3`, `arrayPartition_v1_3`, `arrayFoldLeft/Right`, flatten (per level)
`C(1 + 2n)`; `sort`, `arraySort_v1_3` `C(1 + trunc(5·n·ln n))`; `pushAll` `C(1 + n_other)`;
`insert` `C(1 + max(0, shifted))`; `subArray_v1_3(start, end)` `C(1 + max(0, end − start))` then per copied
element a clone + `C(1)`; `fill(a, v, size)` per index: the write, then `C(3)`; `inArray` (loose equality)
and `search` (strict) `U(1)` then `C(i)` / `C(n)`; plus element creation costs wherever elements are created.
Source lines: `:469`, `:474`, `:485`, `:685-712`, `:799-814`, `:843`, `:937-946`, `:990-1041`, `:1090`,
`:1112`, `:1163`, `:1195-1204`, `:1222`, `:1228-1257`, `:1302-1398`, `:1455`.

Check: v1-3 `intervalToArray([1..2])` → 12 = interval 2 + two element creations (1 + 2 each) + `C(2·2)`
(`TEST/TestInterval.java:360-361`).

### 3.8 Intervals

| Function | Charge | Source |
|---|---|---|
| `intervalToArray`, `intervalToSet`, `range` | `C(2 · resultSize)` after building the result | `IntegerIntervalLeekValue.java:280-499`, `RealIntervalLeekValue.java:252-374` |
| `in`, to-string | `C(1)` | |
| other interval functions | fixed cost only | |

### 3.9 Strings

Source: `StringClass.java:36-140`. Let `L` = length of the subject string, `m` = needle length, and
`search(L, m)` = 1 if m = 0 or m > L, else `1 + ⌊(L − m + 1) · m / 10⌋`.

| Function | Charge |
|---|---|
| `length` | `C(1)` (in addition to the fixed 1) |
| `substring(s, i)` *(0f6)* | `C(4 + ⌊(L − i) / 4⌋)`; an invalid call (result null) `C(4)` |
| `substring(s, i, len)` *(0f6)* | `C(4 + ⌊len / 4⌋)`; an invalid call (result null) `C(4)` |
| `replace(s, a, b)` | `C(max(1, L · max(1, len(b))) + search(L, len(a)))` |
| `indexOf(s, n)`, `contains(s, n)` | `C(search(L, m))` |
| `indexOf(s, n, from)` | `C(search(L − clamp(from, 0, L), m))` |
| `split(s, d[, limit])` (all versions) | `C(max(1 + L, search(L, len(d))))`, then *(0f6)* `C(30 · parts)` once the parts are cut (+ legacy element creation in v1-3) |
| `toLower`, `toUpper` *(0f6)* | `C(1 + L + 8 · wide)`, `wide` = code units above U+007F |
| `startsWith(s, p)`, `endsWith(s, p)` *(0f6)* | `C(1 + min(L, len(p)))` |
| `trim` *(87f)* | `C(⌊L / 64⌋)` |
| `charAt`, `codePointAt`, `fromCodePoint` | fixed cost only |

*(87f)* `number(s)` on a string costs `C(⌊L / 64⌋)` before parsing. A function that keeps its whole
argument answers the same string object (`substring` of all of it, `replace` without an occurrence,
`toLower`/`toUpper` without a change, `trim` without blanks), which matters for the string equality
charge (§3.2).

### 3.10 Objects and class instances

| Operation | Charge | Source |
|---|---|---|
| `{}`/`Object` value: each new field | box `C(1)` | `ObjectLeekValue.java:62-65` |
| `keys()` / `values()` on `{}` (v4+) | `C(1 + fieldCount)` | `ObjectLeekValue.java:387-390` |
| `keys()` on a class instance | `C(1 + fieldCount)` | `AI.java:219-225`, `TEST/TestOperations.java:129-131` |
| to-string of a class instance (no custom `string()` method) | `C(1 + 2·fieldCount)` + field conversions | `AI.java:272` |
| field read/write `o.f` at run time | free (static +1 only) | |

### 3.11 System, JSON, numbers

| Function | Charge | Source |
|---|---|---|
| `debug`, `debugW`, `debugE`, `debugC` | conversion of the value to string, then `C(len(message))` | `SystemClass.java:35-62` |
| `getSourceLine`, `getSourceFile` through a function value | `C(100)` | `SystemClass.java:82-90` |
| `jsonEncode(v)` | while building: `C(10)` per value node visited (shared sub-values re-encoded each time); then `C(10 · max(0, len(json) − nodes))`; failure → error log + attempted `C(100)` | `AI.java:2253-2258`, `JSONClass.java:12-39` |
| `jsonDecode(s)` | `C(10 · len(s))` before parsing; parse failure → log + attempted `C(100)` | `JSONClass.java:41-60` |
| `toFixed` | fixed 40 + `C(len(result) / 3)` in the decimal formatting path | `NumberClass.java:304-306` |
| big integers | *(bcc97d9, by size in 64-bit words, `w(x) = ⌈bits/64⌉`)* creation `C(16)`; comparisons *(87f)* `C(⌊min bits / 512⌋)` (§3.2); an exponent beyond the int range becomes the largest int of the same parity (`(-1L) ** 2³²` is 1, `0L ** 2³²` is 0, `2L ** 2³²` is `OUT_OF_MEMORY`); rendering *(87f)*: `U(10)`, beyond 66 bits `U(100 + bits/128)`, plus on the value's first rendering only `U(max(0, bits·⌊√bits⌋/4096 − bits/128))` (the cropped text is then kept); add/sub/and/or/xor/not `C(1 + 3·max(w))` over the operands; mul `C(mulCost)`; div/mod/remainder `C(max(mulCost, 1 + 3·w(dividend)))`; `**` trivial `C(1 + ⌊bits/1000⌋)` else `C(mulCost(r/2, r/2))` with r = exponent × base bits; shifts `C(1 + w(result))`; `setBit` 1 when unchanged, else `C(1 + 2·w(result))`; to-string (above); radix string `C(2 + ⌊bits²/400⌋/radix + …)`; `bitCount` `C(1 + bits/256)`, `trailingZeros` `C(1 + bits/512)`. mulCost(a, b) = `1 + ⌊max(1, a/64) · max(1, b/64) · 4 / 8⌋`. "…" = `⌊bits/1000⌋` of the receiver. Results over 2²⁰ bits → `OUT_OF_MEMORY`. | `BigIntegerValue.java:75-200`, `:313-414`, `NumberClass.java:190-200` |

### 3.12 v5 typed content checks

Converting a value to a typed container type (`Array<T>`, `Set<T>`, `Map<K, V>`) whose element types are
not all `any` checks the content: `C(size)` for the container, recursively for nested typed containers
(`ContentType.java:109-146`). Example: `Array<integer> a = (=> [1, 2])()` costs 6 in v4, 8 in v5
(`TEST/TestV5Types.java:210-213`). An element type that is a union of non-null types
(`Array<integer | string>`) is checked too (each element must have one of the member types,
else IMPOSSIBLE_CAST(type, members in reverse order, e.g. `string | integer`)); a nullable single
type (`integer | null`) is not (oracle).

### 3.13 Callbacks and dynamic dispatch

- Library functions taking a function argument call it through the function-value path: each call pays the
  callee entry (`C(1)` for user functions/lambdas, or the declared cost for system functions used as values)
  and its body.
- v5 run-time resolution of a built-in method on an `any` receiver: `C(declared − 1)` before the call
  (possibly −1) (`AI.java:4146-4163`).

---

## 4. Standard and fight function costs

### 4.1 Combination rule

- Registry: `LeekFunctions.java:19-470` (standard library) and `GEN/FightFunctions.java:22-657` (fight
  library, installed as "extra" functions, `LeekFunctions.java:654-707`). Each entry has one fixed integer
  cost (3rd argument; entries declared without it have 0).
- There are **no complexity classes**: total cost of a call = static (callee + arguments + fixed cost, §2.4)
  + whatever the implementation charges dynamically (§3, §4.4). The fixed cost is part of the enclosing
  statement's post-charge (or the return pre-charge); dynamic charges happen during the call.
- `.since(5)` variants (v5 signatures) keep the declared cost (`LeekFunctions.java:716-722`).

### 4.2 Standard library fixed costs

| Cost | Functions |
|---|---|
| 0 | `clone`, `substring`, `replace`, `indexOf`, `split`, `toLower`, `toUpper`, `startsWith`, `endsWith`, `contains`, all Array functions not listed below, all Map functions not listed below, all Set functions not listed below, `intervalToArray`, `intervalToSet`, `jsonEncode`, `jsonDecode`, loadout functions |
| 1 | `typeOf`, `abs`, `min`, `max`, `ceil`, `floor`, `round`, `signum`, `bitCount`, `trailingZeros`, `bitLength`, `setBit`, `testBit`, `leadingZeros`, `bitReverse`, `byteReverse`, `rotateLeft`, `rotateRight`, `realBits`, `isFinite`, `isInfinite`, `isNaN`, `length`, `codePointAt`, `count`, `arrayGet`, `arrayClear`, `mapSize`, `mapClear`, `mapContainsKey`, `setClear`, `setContains`, `setSize`, `setIsEmpty`, `intervalMin`, `intervalMax`, `intervalSize`, `intervalIsEmpty`, `intervalIsBounded`, `intervalIsRightBounded`, `intervalIsLeftBounded`, `intervalIsClosed`, `intervalIsRightClosed`, `intervalIsLeftClosed`, `getBlue`, `getOperations`, `getMaxOperations`, `getInstructionsCount`, `getUsedRAM`, `getMaxRAM`, `getUsedDebug`, `getMaxDebug`, `fileRead`, `getSourceLine`, `getSourceFile` |
| 2 | `exp`, `hypot`, `randInt`, `push`, `pop`, `isEmpty`, `mapIsEmpty`, `mapGet`, `mapRemove`, `setRemove`, `intervalContains`, `getRed`, `getGreen` |
| 3 | `number`, `cos`, `sin`, `acos`, `asin`, `atan`, `toRadians`, `toDegrees`, `sqrt`, `rand`, `randFloat`, `randReal`, `bitsToReal`, `mapReplace`, `mapPut`, `setPut`, `intervalAverage`, `intervalIntersection`, `intervalCombine` |
| 4 | `tan`, `atan2`, `log`, `charAt` |
| 5 | `cbrt`, `log2`, `log10`, `trim`, `getTimestamp` |
| 6 | `string`, `hexString` |
| 7 | `pow`, `color`, `getColor` |
| 9 | `binString` |
| 10 | `isPermutation`, `fromCodePoint` *(0f6, was 6)*, v5 test asserts (`assert`, `assertEquals`, …) |
| 40 | `toFixed` |
| 50 | `getDate`, `getTime` |
| 100 | `unknown`, `debug`, `debugW`, `debugE`, `debugC` |

### 4.3 Fight function fixed costs

Source: `GEN/FightFunctions.java` (constants `MOVE_COST = 500`, `FULL_SEARCH_COST = 38 080` at
`GEN/FightClass.java:551-552`).

| Cost | Functions |
|---|---|
| 0 | `getPathLength`, `getPath`, `getMessages`, `show`, `getLoadout`, `getInventory`, `getCurrentLoadout` |
| 5 | `getCell`, `getLeek`, `getEntity`, `getSide`, `getCellX`, `getCellY`, `getCellFromXY`, `getMapType`, `getFightID`, `getWinner`, `getMessageAuthor`, `getMessageType`, `getMessageParams` |
| 6 | `getCellContent` |
| 10 | `isSummon`, `isInlineWeapon`, `weaponNeedLos`, `isInlineChip`, `chipNeedLos`, `isChip`, `isEmptyCell`, `isObstacle`, `isLeek`, `isEntity`, `getFightType`, `getFightContext`, `isBatchFight`, `getFightBoss` |
| 15 | most single-value getters: `getLife`, `getForce`, `getStrength`, `getAgility`, `getScience`, `getWisdom`, `getResistance`, `getMagic`, `getStat`, `getWeapon`, `getName`, `getTP`, `getMP`, `getTotalTP`, `getTotalMP`, `getTotalLife`, `getPower`, `getAbsoluteShield`, `getRelativeShield`, `getDamageReturn`, `setWeapon`, `isEnemy`, `isAlly`, `isAlive`, `isDead`, `getLevel`, `getFrequency`, `getCores`, `getRAM`, `getTeamName`, `getCompositionName`, `getFarmerName`, `getFarmerCountry`, `getTeamID`, `getFarmerID`, `getAIName`, `getAIPath`, `getAIID`, `getSummons`, `getType`, `getSummoner`, `isStatic`, `getBirthTurn`, `getLeekID`, `getItemUses`, all `getWeapon*`/`getChip*` scalar getters (`MinScope`, `MaxScope`, `MinRange`, `MaxRange`, `LaunchType`, `Cost`, `Name`, `Failure`, `Area`, `MaxUses`, `getChipCooldown`), `isWeapon`, `getDistance`, `getCellDistance`, `getLeekOnCell`, `getEntityOnCell`, `isOnSameLine`, `getBulbType`, `getPlantType`, `getPlantTrigger`, `getAwakeningZone`, `getMobType`, `getChestType`, `getTurn`, `getAlliedTurret`, `getEnemyTurret`, `sendTo`, `clearMarks`, `getRegister` |
| 16 | `deleteRegister` |
| 20 | `getNextPlayer`, `getPreviousPlayer` |
| 25 | `getEffects`, `getLaunchedEffects`, `getStates`, `getPlantTriggers`, `getNearestEnemy`, `getAliveEnemiesCount`, `getDeadEnemiesCount`, `getEnemiesCount`, `getNearestAlly`, `getDeadAlliesCount`, `getAlliesCount`, `getRegisters` |
| 30 | `say`, `lama`, `getEntityTurnOrder`, `getCurrentCooldown`, `getCooldown`, `pause` |
| 31 | `lineOfSight`, `getFarestEnemy`, `getFarthestEnemy`, `getFarestAlly`, `getFarthestAlly` |
| 35 | `getNearestEnemyTo`, `getNearestEnemyToCell`, `getNearestAllyToCell`, `getNearestAllyTo` |
| 40 | `getStats`, `getChips`, `getComponents`, `getWeaponTargets`, `getChipTargets`, `getBulbChips`, `getBulbCharacteristics`, `getBulbStats`, `sendAll` |
| 45 | `canUseWeapon`, `canUseWeaponOnCell`, `canUseChip`, `canUseChipOnCell` |
| 50 | `getWeapons`, `getEnemiesLife`, `getAlliesLife`, `setRegister`, `sendNotification` |
| 78 | `listen`, `getWeaponEffectiveArea`, `getChipEffectiveArea` |
| 85 | `getObstacles` |
| 100 | `getAliveEnemies`, `getDeadEnemies`, `getEnemies`, `getAllies`, `getAliveAllies`, `getAliveAlliesCount`, `getDeadAllies`, `setLoadout` |
| 125 | `getPassiveEffects`, `getWeaponEffects`, `getWeaponPassiveEffects`, `getChipEffects` |
| 164 | `mark`, `markText` |
| 200 | `getAllWeapons`, `getAllEffects`, `getAllChips` |
| 500 | `resurrect`, and every move function (`moveToward`, `moveTowardCell`, `moveTowardLeeks`, `moveTowardEntities`, `moveTowardCells`, `moveTowardLine`, `moveAwayFrom`, `moveAwayFromCell`, `moveAwayFromCells`, `moveAwayFromLeeks`, `moveAwayFromEntities`, `moveAwayFromLine`) |
| 1 750 | `summon` |
| 3 000 | `useWeapon`, `useWeaponOnCell`, `useChip`, `useChipOnCell` |
| 25 834 | `getCellsToUseWeapon`, `getCellsToUseWeaponOnCell`, `getCellsToUseChip`, `getCellsToUseChipOnCell` |
| 38 080 | `getCellToUseWeapon`, `getCellToUseWeaponOnCell`, `getCellToUseChip`, `getCellToUseChipOnCell` |

### 4.4 Fight functions with dynamic charges

Let `d` = cell distance between start and target (`Pathfinding.getCaseDistance`), `S` = number of cells the
path search closed (`Map.getSearchedCells()` delta; A* increments once per cell popped and closed,
`GEN/Map.java:1170-1176`; the "closest reachable cell" BFS increments once per dequeued cell, `:1474-1477`).

| Function | Dynamic charge | Source |
|---|---|---|
| `getPathLength(c1, c2[, ignore])` | `C(100)` first; null/invalid cells → stop; same cell → 0 more; else `C(20·d²)`, then ignore-list `C(size)`, then after the search `C(20 · max(0, S − d²))` | `GEN/FieldClass.java:54-87`, `:47-52` |
| `getPath(c1, c2[, ignore])` (v4 and v1-3) | no `C(100)`; otherwise as above | `:93-152` |
| ignore list argument (any function that takes cells/leeks to ignore) | `C(size of the list)` | `GEN/EntityAI.java:778-779` |
| `moveToward(e[, mp])` | `C(2000)` then after moving `C(clamp(20·S − 500, 0, 37 580))` | `GEN/FightClass.java:592-598`, `:561-564` |
| all other move functions | after moving `C(clamp(20·S − 500, 0, 37 580))` (no extra 2000) | `GEN/FightClass.java:612-880` |
| `getMessages([leek])` | `C(100)`, then (if the box is readable) `C(100 · messageCount)`; converting each message to a value clones its payload (§3.3) or, across array families, `C(1 + n)` per converted container | `GEN/NetworkClass.java:77-95`, `GEN/EntityAI.java:68-121` |
| loadout JSON parse | `C(10 · len(json))` | `GEN/LoadoutClass.java:61-62` |
| `getInventory`-style reads | `C(10 + available + availablePieces)` | `GEN/LoadoutClass.java:325-334` |
| current-loadout read | `C(10 + weapons + chips + templates)`, then the result is built from JSON: `C(1)` per object field | `GEN/LoadoutClass.java:416-420` |
| actions refused during hooks; null target warnings | log charges (§1.8) | |

**Open:** `S` depends on the exact A*/BFS implementation (heap order and tie-breaking, neighbour order,
walkability/occupancy rules); exact parity requires porting `GEN/Map.java` search code literally.
Functions returning built containers also pay the containers' RAM, and in v1-3 the legacy element creation
costs of §3.7 (e.g. `getPath_v1_3` pushes each cell).

---

## 5. RAM accounting

### 5.1 Unit and limits

- Unit: one 8-byte "quad" (`AI.java:104-105`). Default limit 12 500 000 units (`AI.java:98`).
- Fight limit: `min(50, entity RAM characteristic) × 2 000 000` units (`GEN/EntityAI.java:408-416`),
  recomputed with the operation limit after `beforeFight` hooks.
- RAM is **not** reset between turns; it is a running total of live tracked objects.

### 5.2 What is counted

| Value | Units | Source |
|---|---|---|
| Array (v4) | 11 + 1 per element (initial size at construction; +1 per push/insert/unshift; −1 per removal; results built in bulk are re-synchronised to 11 + size) | `ArrayLeekValue.java:139`, `:145-198`, `:686-801` |
| Map | 15 + 2 per entry | `MapLeekValue.java:32`, `:38-113`, `:181-183` |
| Set | 18 + 1 per element | `SetLeekValue.java:65`, `:75-110`, `:179-192`, `:241-243` |
| `{}` / `Object` value | 18 + 2 per field | `ObjectLeekValue.java:26-65` |
| class instance | 9 (once, from the root class) + 2 per declared field, allocated by each class level that declares fields; clone: 9 + 2·fieldCount | `ClassDeclarationInstruction.java:803-809`, `LeekOperations.java:97`, `AI.java:111-113` |
| legacy array | 6 + 12 per element | `LegacyArrayLeekValue.java:31-32`, `:1537-1541`, `:1614-1617` |
| big integer | ⌊bitLength / 64⌋ | `BigIntegerValue.java:402-406` |
| compiled code | ⌊bytecodeSize × 2 / 8⌋, divided equally (integer division) among the entities running the same AI class in the fight | `AI.java:639-656`, `JavaCompiler.java:373`, `:628`, `GEN/EntityAI.java:419-428` |
| strings, numbers, booleans, intervals, boxes, closures | 0 | |

Strings are instead capped: building a string longer than 2²⁵ characters in `join`, container-to-string,
object-to-string or JSON encoding logs a warning and raises `OUT_OF_MEMORY` (`AI.java:99-100`, `:687-692`).
Plain `+` concatenation has no cap (only its length charge).

### 5.3 When it is checked

- Only on increases: every allocation and every growth calls the overflow check; decreases never do
  (`AI.java:695-712`).
- Check: if total > limit (strictly greater): first account for objects already garbage-collected; if still
  over, force a JVM GC, wait and re-poll up to 100 times; if still over, log a warning
  "[RAM error] RAM used: N" and raise `OUT_OF_MEMORY` (`AI.java:714-741`).
- Several helpers increase RAM before charging operations, others after (e.g. `pushAll`, `unshift`: RAM first;
  `insert`: operations first) — this decides which error fires first when both limits are near.
- `getUsedRAM()` returns the total after polling collected objects (`AI.java:466-469`).

### 5.4 Error

`OUT_OF_MEMORY` ends the turn like any run-time error (logs `U(10 000)`), and **disables the AI for the rest
of the fight** (`GEN/EntityAI.java:763-765`); later turns log an AI error action instead of running
(`GEN/Fight.java:427-434`).

**Open (non-determinism):** RAM of dead objects is returned only when the JVM garbage collector has cleared
them (weak references polled from a reference queue), so the reported RAM and the exact out-of-memory point
are not deterministic in the reference. A reimplementation must choose a policy (e.g. release at
unreachability); bit-exact parity is impossible. The code-RAM term depends on JVM bytecode size and cannot
be reproduced either.

Policy of this implementation (`leekscript-runtime`, `Ram`): containers are reference counted; a container's
units are released as soon as its last reference is dropped. Containers that only a **reference cycle**
keeps alive (two arrays holding each other, an instance whose field holds itself, a closure that captures
itself, an instance in a static field of its own class) are not collected during the AI's life: they keep
their units until the AI ends, where everything the AI allocated is released, cycles included: when the `Ai`
is dropped, its static fields and its closures' captures are emptied, its variables dropped, then the
containers that nothing outside the AI's containers reaches are freed (the AI's live containers are registered
with its RAM handle, `Ram::collect_cycles`, trial deletion); a container the host kept stays intact. The
reference collects unreachable cycles like any garbage, in particular when an allocation goes over the limit
(§5.3: forced GC, then re-poll), so a program that keeps creating garbage cycles can run out of memory here and
not in the reference. **Open:** collecting cycles at the over-limit check (`Ram::collect_cycles` before raising
`OUT_OF_MEMORY`; cycles through closures would first need the closures' captures in the graph) would follow
the reference more closely; it is not done, pending a comparison with the reference on such programs.

---

## 6. Version differences in counting

| Area | v1 | v2-v3 | v4 | v5 |
|---|---|---|---|---|
| Local declarations | box `C(1)` then `C(cost)`; assignable values cloned | `P(e, 1+cost)` | same | same |
| Function parameters | each boxed `C(1)`, non-`@` cloned (§3.3) | free unless captured | same | same |
| Lambda parameters | each boxed `C(1)` | free unless captured | same | same |
| Foreach | +1 per element extra (value; and key in key/value form) unless `@` | — | — | — |
| Globals | box `C(1 + cost)` once | `P(e, cost)` + `C(1)` once | same | non-persistent top-level `var` (v5 modules) re-initialised each run |
| Arrays | legacy arrays (§3.7) | legacy | dense `Array` + `Map` (§3.4-3.5) | same |
| `==`, `!=` | loose `eq` (string charges) | loose | strict (`equals_equals`, mostly free) | same |
| `^=` | power-assign (+7) | bit-xor-assign (+1) | same | same |
| Division / modulo by zero | runtime error `C(10 000)` | IEEE result, no charge | same | same |
| Constant folding of `if` | yes | yes | yes | yes |
| Eliminated calls (§2.6) | no | yes | yes | yes |
| Free top-level `!` in conditions | no | no | no | yes (`LanguageFeature.java` FREE_NEGATION_IN_CONDITION) |
| Typed container content checks (§3.12) | no | no | no | yes |
| OO methods / namespaces | — | — | — | same total as free form (§2.4) |
| `mapPut` | — | — | returns inserted value | returns previous value; same `U(3)` |
| `split` default limit | 0 | 0 | 0 | −1 (keeps trailing empties; same charge formula, different result size) |
| `x += y` where `x` is not a plain local (global, field, element, captured) | `+` semantics: new container, `+` charges (§3.2) | same | same | in place (`+=` charges, §3.2) |
| Real-to-string | locale `DecimalFormat` | `Double.toString` | same | same |

Sources: `Box.java:29-38`, `FunctionBlock.java:640-725`, `ForeachBlock.java:224-238`,
`ForeachKeyBlock.java:233-276`, `LeekGlobalDeclarationInstruction.java:103-132`,
`LeekExpression.java:869-898`, `Operators.java:131`, `AI.java:1821-1850`, `AI.java:2153-2163`,
`LeekFunctionCall.java:555-560`, `MapLeekValue.java:117-130`, `StringClass.java:107-111`,
`LanguageFeature.java` (`FREE_NEGATION_IN_CONDITION`, `TYPED_CONTENT_CHECK`, `IN_PLACE_ADD_EQ`, `OO_STDLIB`).

`x += y` on a plain local always uses the in-place helper; on any other target the helper is chosen once per
AI by version (`AI.java:345`, `:1894-1900`, `:1906-1920`).

---

## 7. Open points (summary)

1. Fork provenance: v5, call elimination, A* metering, typed checks may not match the live game (§0).
   Legacy arrays *(87f)* charge `U(steps − 8)` when a hash-chain walk passes more than 8 links (keys colliding
   in one bucket); not reproduced (it needs the reference's bucket layout and only adversarial keys reach it).
2. Stack-overflow depth is JVM-dependent (§1.2).
3. Summon/bulb operations seem absent from the `ops` report; production statistics manager not available (§1.6).
4. Checked vs unchecked 10 000-op log charges must be classified per call site in fight code (§1.8).
5. Comparator-based sorts: TimSort call sequence must be reproduced exactly (§3.4); `Math.log` ulp agreement.
6. Path search cell counts require a literal port of the generator's A*/BFS (§4.4).
7. RAM release timing is GC-dependent; code RAM depends on JVM bytecode size; garbage reference cycles are
   released only when the AI ends, not at the over-limit check (§5.4).
8. Calling a user function through a function value with missing arguments evaluates defaults in a wrapper
   that does not charge their static cost (`FunctionBlock.java:862-874`) — unverified by tests.
