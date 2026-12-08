# LeekScript versions 1, 2 and 3 (legacy) — differences from version 4

Clean-room specification of the three legacy language versions, written as a **delta against
version 4** as described in `syntax.md`, `semantics.md`, `operations.md` and `stdlib.md` (cited as
`syntax §x`, `semantics §x`, `operations §x`, `stdlib §x`). Anything not mentioned here behaves as in
v4. The reference implementation was read for facts only; nothing here is copied code. Every
non-obvious rule was checked against the Java oracle (`cargo xtask oracle eval '<code>' --version N`,
i.e. the official implementation at the pinned commit; its `result` field is the `export` rendering
of the returned value).

## 0. Conventions

* **Citations.** `File.java:line` refers to `old/reference/leekscript/src/main/java/leekscript/…`
  (file names are unique): `LexicalParser.java`, `WordCompiler.java` (compiler/), `LeekExpression.java`,
  `LeekVariable.java`, `LeekFunctionCall.java`, `LeekArrayAccess.java`, `LeekString.java`, `Operators.java`
  (compiler/expression/), `FunctionBlock.java`, `AnonymousFunctionBlock.java`, `ForeachBlock.java`,
  `ForeachKeyBlock.java`, `MainLeekBlock.java` (compiler/bloc/), `LeekVariableDeclarationInstruction.java`,
  `LeekGlobalDeclarationInstruction.java`, `LeekReturnInstruction.java`, `ClassDeclarationInstruction.java`
  (compiler/instruction/), `AI.java`, `LeekFunctions.java`, `LeekOperations.java`, `LeekValueManager.java`,
  `Wrapper.java` (runner/), `LegacyArrayLeekValue.java` (abbreviated **`LA.java`**), `Box.java`,
  `ClassLeekValue.java`, `ObjectLeekValue.java` (runner/values/), `ValueClass.java`, `StringClass.java`
  (runner/classes/). `test:X.java:n` = `src/test/java/test/X.java`. `conf:` = a case of
  `conformance/cases.json` (min..max version shown).
* **oracle:** `snippet` → result (`ops=n` when relevant). Results are shown as the oracle prints them
  (`export` form). A result printed for several versions is written `v1: … | v2–3: … | v4: …`.
* **Open:** behaviour that could not be pinned down, depends on the environment, or looks accidental.
* `C(n)`, `U(n)`, `P(e, n)` are the checked / unchecked / post charges of `operations §0`.
* "Legacy array" = the single container type of v1–3 (`LA.java`), written `LArray` below.
* The version is chosen by the host or by the `// @version: N` pragma (`syntax §1.2`); every value
  1–3 is public.

### 0.1 Reading guide

The three legacy versions are cumulative steps towards v4:

| | what it adds compared with the previous version |
|---|---|
| **v1** | the original language: no classes, no objects, PHP-like arrays with **value semantics**, `@` references, locale-formatted reals, keywords case-insensitive |
| **v2** | reference semantics everywhere (`@` deprecated), classes and objects, `.` member access, `\"`/`\\` escapes, `^=` = xor-assign, IEEE division, `Double.toString` printing |
| **v3** | case-sensitive keywords, the v3 reserved words (`switch`, `final`, …), `switch`, built-in class names (`Array`, `Integer`, …), system-call arity errors, `VALUE_IS_NOT_AN_ARRAY` logs |
| **v4** | separate dense `Array` and `Map`, strict `==`, slices, `?:`, annotations, removed legacy functions |

The single biggest design decision for an implementer is the **legacy array** (§3) and, for v1 only,
the **cell model with copy-on-store** (§4).

---

## 1. Syntax

### 1.1 Lexer

1. **Keyword table and case.** Every keyword has a minimum version (`LexicalParser.java:70-141`,
   full table in `syntax §2.4`): v1 words `and or xor as var global return for if while in break
   continue true false do function not null else include`; v2 adds `instanceof constructor static
   super class extends new this private protected public`; v3 adds `final abstract await import
   export goto switch catch const char enum eval case float double byte try void with yield finally
   interface long let native package implements int short throws throw transient volatile default
   synchronized typeof`. Below its version a word is an ordinary identifier.
2. **v1–2 keywords are case-insensitive**: the lexer looks the lower-cased word up and emits a token of
   the keyword's kind **with the original spelling** (`LexicalParser.java:477-495`). Exception: `class`
   is a keyword only when spelled exactly `class` (`:488-491`), so `Class`/`CLASS` stay identifiers in
   v2 (`Class` is then the built-in class, §5.9). v3+: exact, case-sensitive lookup.
   oracle: `VAR x = 1; IF (x == 1) { RETURN 'a' } ELSE { RETURN 'b' }` → v1–2 `"a"`, v3 parse errors.
   conf: `return TRUE`, `return Not true`, `return NULL`, `return FUNCTION() {}` (1–2).
3. Because the token keeps its spelling, every parser rule that compares the **text** fails for an
   upper-case keyword (`syntax §2.4` rule 6). Observed consequences in v1–2:
   * `and`, `or` work in any case (re-spelled `&&`, `||` by the lexer); `not` works in any case
     (token kind NOT). oracle: `return True AND False OR TRUE` → v1–2 `true`.
   * `xor` and `instanceof` work **only in lower case**: an upper-case spelling is an OPERATOR token
     whose text is not in the operator table. oracle: `return 1 XOR 1` → v1–2
     `CANT_ADD_INSTRUCTION_AFTER_BREAK`.
   * `FOR (VAR i = 0; …)` → `VARIABLE_NAME_EXPECTED`; `for (var v IN t)` → `KEYWORD_UNEXPECTED` (all
     versions); `DO { } WHILE (…)` → `WHILE_EXPECTED_AFTER_DO`. `ELSE IF` works (an `else` followed by an
     ordinary `if` statement). (oracle, v1–2.)
   * `var INSTANCEOF = 1` → v2 `VARIABLE_NAME_UNAVAILABLE` (reserved, case-insensitive), v1 and v3+ fine.
4. **Comments.** v1 only: `/*` immediately followed by `/` is the complete comment `/*/`
   (`LexicalParser.java:711-714`). conf: `/*/ return 1` → `1` (v1); `/*// basic; */ return 12;` →
   `OPERATOR_UNEXPECTED` (v1).
5. **`.`** v1: a lone `.` (not `..`) is not a token — error `INVALID_CHAR` (`LexicalParser.java:410-413`).
   So member access, `.5`, `x.y` do not exist in v1. oracle: `var x = .5` → v1 `INVALID_CHAR`, v2+
   `VALUE_EXPECTED`; `x.toto` → v1 `INVALID_CHAR`. `1.` and `1..2` lex as in v4.
6. **String escapes** (`LeekString.java:65-107`, `syntax §2.6`): v1 decodes only `\n` and `\t`; every
   other backslash is kept, including `\\` (two backslashes) and `\"`/`\'` (backslash kept, and the
   quote does not close the string because the lexer's escape toggle is version-independent). v2+
   additionally decodes `\"` → `"` and `\\` → `\`. `\'` keeps its backslash in **every** version.
   oracle: `return length("a\\b")` → v1 `4`, v2+ `3`; `return "a\"b"` → v1 `"a\"b"`, v2+ `"a"b"`;
   `return 'a\'b'` → `"a\'b"` in all versions. conf: `length("abc\"def")` → 8 (v1).
7. Number literals, `∞`, `π`, big-integer `L` suffix, `0x`/`0b`, `_` separators: same lexing and
   values in all versions (oracle: `12L`, `0b101`, `1_000`, `∞` identical v1–4). Only their printing
   differs (§5).
8. No `${…}` interpolation before v5 (`LexicalParser.java:559`).

### 1.2 Operators

| Operator | v1 | v2 | v3 | v4 | Source |
|---|---|---|---|---|---|
| `==`, `!=` | loose `eq` | loose | loose | strict `equals_equals` | `LeekExpression.java:869-899,960-978,1295-1308` |
| `===`, `!==` | strict, no warning | same | same | strict + `TRIPLE_EQUALS_DEPRECATED` | `LeekExpression.java:1515-1517` |
| `^=` | **power**-assign | xor-assign | xor-assign | xor-assign | `Operators.java:131-136` |
| `@expr` | reference (§4) | no-op + `REFERENCE_DEPRECATED` | same | same | `LeekExpression.java:1511-1513` |
| `.` member access | — (lexer) | yes | yes | yes | §1.1.5 |
| `new`, `instanceof` | identifiers | yes | yes | yes | `WordCompiler.java:2938` |
| `{…}` object literal | — (`VALUE_EXPECTED`) | yes | yes | yes | `WordCompiler.java:2885` |
| slice `a[s:e:k]` | — | — | — | yes | `WordCompiler.java:2621-2650` |
| elvis `a ?: b` | — | — | — | yes | `WordCompiler.java:129-138` |

* Everything else (`**`, `\`, `\=`, `??`, `??=`, `?[`, bit operators, `>>>`, `xor`, `in`, `not in`,
  `as`, `is`, lambdas `x -> e` / `(a, b) => e`, default parameters, typed declarations, intervals
  `[a..b]`, set literals `<…>`) parse identically in v1–4 (`syntax §11`). oracle: `2 ** 10`,
  `7 \ 2`, `null ?? 5`, `(x -> x * 2)(3)`, `<1, 2>`, `[1..3]` give the same values in v1–4.
* A colon inside `[…]` after an index → `CLOSING_SQUARE_BRACKET_EXPECTED` in v1–3 (conf:
  `[1, …][0:5]`, 1–3). `null ?: 3` → `OPERATOR_UNEXPECTED` + `UNCOMPLETE_EXPRESSION` in v1–3 (oracle).
* `?.` is not an operator in any version ≤ 4 (oracle: `f?.()` fails in v1–4).
* **Diagnostics tied to `==`** (`LeekExpression.java:1700-1710`): `COMPARISON_ALWAYS_FALSE/TRUE` is
  emitted for `===`/`!==` in every version but for `==`/`!=` only from v4. oracle: `1 === '1'` warns in
  v1–4; `'1.0' == 1` warns only in v4 (and is `true` in v1–3, §5.3).
* **v1 lone `not`**: an expression consisting only of the prefix `not` (no operand) is turned into a
  variable named `not` (`WordCompiler.java:2995-3001`), which then fails as an unknown variable.
  oracle: `return not` → v1 `UNKNOWN_VARIABLE_OR_FUNCTION [not]`, v2+ `UNCOMPLETE_EXPRESSION [!null]`.

### 1.3 Literals

1. **Array literals** (`WordCompiler.java:3135-3195,3256-3318`): in v1–3, `[]`, `[:]`, `[e, …]` and
   `[k : v, …]` all build a **legacy array** (§3). `[:]` is the empty legacy array (flagged
   key/value, which has no runtime effect). `typeOf([:])` → `4` (array) in v1–3, `8` in v4 (oracle).
2. Mixing forms: a `k : v` element in a list literal → `ASSOCIATIVE_ARRAY`; a plain element in a
   key/value literal → `SIMPLE_ARRAY` (all versions; oracle `[1, 'x': 2, 3]`).
3. **Duplicate keys** in a key/value literal: warning `MAP_DUPLICATED_KEY` in v1–3 (every earlier
   equal key), error in v4; the last value wins. oracle: `return [1: 2, 1: 3]` → v1–3 `[1 : 3]` + W.
   conf: `testMap_duplicated_key` (1–3).
4. Interval and set literals exist from v1 (oracle `[1..3]`, `<1, 2>` in v1).
5. Object literals `{k: v}` and `new` need v2 (`WordCompiler.java:2885,2938`). In v1 a `{` in expression
   position is `VALUE_EXPECTED`; so is a bare block `{ … }` statement (conf: `var b = 0 { b = 12 }` →
   `VALUE_EXPECTED`, v1). In v2–4 a bare block parses as an object literal (`syntax §3.3` rule 5).

### 1.4 Statements and declarations

1. **`class`** declarations: v2+ and only in the main block (`WordCompiler.java:750,1818`). In v1
   `class` is an identifier (oracle: `class A { } return A` → v1 parse errors).
2. **`switch`**: v3+ (`syntax §4.6`). In v1–2 `switch`, `case`, `default` are identifiers
   (oracle: `var switch = 3; return switch` → v1–2 `3`, v3+ `VARIABLE_NAME_UNAVAILABLE`).
3. **Annotations** (`@name` before declarations or class members): v4+ only
   (`WordCompiler.java:1856-1857,2114`). In v1–3 an `@` is always the reference operator.
4. **`@` declarations**: `for (var @v in …)`, `for (@k : @v in …)`, `function f(@p)`,
   `function(@p)` are accepted in every version; v2+ add warning `REFERENCE_DEPRECATED` at the `@`
   (`WordCompiler.java:1064,1416,1441,3368`). Their meaning is §4.
5. **`Function` type keyword quirk**: in v1–2, `Function` lexes as the keyword `function`
   (case-insensitive), so `Function f = …` → `OPERATOR_UNEXPECTED` (oracle, v1–2; fine in v3+), and
   `var Function = 1` is `VARIABLE_NAME_UNAVAILABLE` in all versions.
6. **Typed declarations** (`integer x = 1`, `Array a`, typed parameters, `=> T` return types) parse in
   every version (conf: `testV1_typedReturn`, 1–1). Runtime differences in §4.6 and §6.
7. Semicolons and newlines: same rules as v4 (all optional; `return` takes the next line's
   expression — oracle `return \n5` → 5 in v1–4).

### 1.5 Name availability (analysis)

1. **Reserved words** (`WordCompiler.java:3445-3456`): v3+ — a name is a keyword iff its token is not an
   identifier and its text is in the reserved list; v1–2 — iff its **lower-cased** text is in the list,
   whatever the token kind. But a variable/function name is rejected for being a keyword **only from v3**
   (`isAvailable`, `WordCompiler.java:3466-3472`); in v1–2 only clashes with globals, user functions and
   visible variables count, plus the declaration parser's own requirement that the name token be an
   identifier. Hence words that are not yet keywords are free: `var new = 3` in v1 (conf:
   `var new = 12 var b = @new`, v1), `global final = 2` in v1 (conf), `var switch` in v1–2. In v2 the
   v2 keywords, in any case (`new`, `this`, `INSTANCEOF`), are keyword tokens and give
   `VARIABLE_NAME_UNAVAILABLE` (oracle).
2. **Local declarations** (`LeekVariableDeclarationInstruction.java:413-431`): from v2 a local cannot
   take the name of a global or of a user function; `this` is rejected from v2.
3. **Globals** (`WordCompiler.java:3497-3503`): v1–2 reject (case-insensitively) exactly `in global var
   for else if break return do while function true false null`; v3+ reject every keyword.
4. **Function redefinition by assignment** (`LeekExpression.java:1480-1490`): in v1–3, `f = value` where
   `f` names a user or system function is legal and turns the name into a variable for the whole
   program; compound forms (`f += …`, `f++`) are `CANNOT_REDEFINE_FUNCTION` in every version, but once
   a plain assignment exists anywhere they apply to the variable. v4: `CANNOT_REDEFINE_FUNCTION`.
   oracle: `cos = 1; return cos` → v1–3 `1`; conf: `testRedefinition` (1–3), e.g.
   `function f() { count = 10; count /= 2; return count; } return f()` → v1 `5`, v2–3 `5.0`.
5. Implicit declaration by assignment does **not** exist: `function f() { x = 5 }` →
   `UNKNOWN_VARIABLE_OR_FUNCTION` in v1–4 (oracle). (This settles `syntax §12` open point 10.)

### 1.6 Diagnostics that differ by version

| Diagnostic | v1 | v2 | v3 | v4 | Source |
|---|---|---|---|---|---|
| `REFERENCE_DEPRECATED` (W) on `@` | — | W | W | W | `LeekExpression.java:1511` |
| `TRIPLE_EQUALS_DEPRECATED` (W) | — | — | — | W | `LeekExpression.java:1515` |
| `COMPARISON_ALWAYS_*` on `==`/`!=` | — | — | — | W | `LeekExpression.java:1700-1710` |
| `INVALID_PARAMETER_COUNT` on a **system** call (E) | — | — | E | E | `LeekFunctionCall.java:1741-1745` |
| `FUNCTION_NOT_AVAILABLE [min, v]` (E) | v4-only functions (§8.1) | same | same | — | `LeekFunctionCall.java:1731-1737` |
| `REMOVED_FUNCTION(_REPLACEMENT) [3, v(, repl)]` (E) | — | — | — | v1–3-only functions (§8.1) | `LeekFunctionCall.java:1714-1729`, `LeekFunctions.java:785-800` |
| `DUPLICATED_METHOD`, `DUPLICATED_CONSTRUCTOR` (overlapping arity) | n/a | W | W | E | `ClassDeclarationInstruction.java:342,362,400` |
| `MAP_DUPLICATED_KEY` | W | W | W | E | §1.3 |
| `CANNOT_REDEFINE_FUNCTION` on `f = x` | — | — | — | E | §1.5.4 |

* System calls with a wrong argument count in v1–2: the analyzer's warning
  `INVALID_PARAMETER_COUNT` (W) and type warnings still appear, but the program runs; missing
  arguments are `null`, extra ones are ignored. oracle: `return sqrt()` → v1 `0`, v2 `0.0`;
  `return sqrt(4, 5)` → v1 `2`, v2 `2.0`, v3+ error. conf: `cos()` → v1 `1`, v2 `1.0`.
  User-function arity errors are the same in all versions (oracle `function f(a) {} f(1, 2)` → E).

---

## 2. Value model overview

| Kind | v1 | v2–v3 | v4 |
|---|---|---|---|
| null, boolean, integer (i64), real (f64), string, big_integer, interval, set, function | as v4 | as v4 | — |
| array | **legacy array** (ordered hash, integer/string keys) | legacy array | dense `Array` |
| map | — (`[k: v]` is a legacy array) | legacy array; a `Map`-typed variable may still hold a v4 map (§6.2) | `Map` |
| object `{}`, class instance, class | — | as v4 | as v4 |
| storage | every variable/parameter/global/element is a **cell**; stores copy (§4) | reference semantics | reference |

Integer/real distinction exists in **every** version (Java `Long` vs `Double`); v1 only hides it when
printing (§5.1). oracle: `typeOf(15/3)` → `1`, `return 15/3` → v1 `5`, v2+ `5.0`.

`typeOf` codes are the same in all versions (array = 4 also for legacy arrays, `TYPE_MAP` = 8 exists but
no literal produces it before v4).

---

## 3. The legacy array (v1–v3)

`LA.java`. One container type plays both the list and the map role.

### 3.1 Structure

1. A sequence of **elements** in insertion order; each element has a **key**, a hash-table entry and a
   **value cell** (a box) (`LA.java:252-298`). Iteration, printing, `count`, sorting etc. follow the
   sequence order, not the key order.
2. **Keys** are integers (i64) or strings (and class instances / native objects, kept as is). Key
   normalisation, applied to every read, write and `removeKey` (`transformKey`, `LA.java:454-461`):
   integer → itself; string → itself (so `"1"` and `1` are **different** keys); anything else →
   to-integer (`semantics §3.2`: reals truncated, booleans 1/0, null 0).
   oracle: `var a = [1,2,3]; a[1.7] = 9; a[true] = 8; a[null] = 7` → `[7, 8, 3]`;
   `a['1'] = 5` on `[]` → `["1" : 5]`, `a[1]` → `null`. conf: `[5: 12][5.7]` → `12`.
3. **Next index** `nextIndex` (initially 0): whenever an element with integer key `k ≥ nextIndex` is
   created, `nextIndex = k + 1` (`LA.java:1555-1561`). `push` uses `nextIndex` as key. Negative or
   string keys never lower it. oracle: `a = []; a[-3] = 1; push(a, 2)` → `[-3 : 1, 0 : 2]`;
   `a = [1]; a['x'] = 2; a[5] = 3; push(a, 4)` → `[0 : 1, "x" : 2, 5 : 3, 6 : 4]`.
4. **Reindex** (`LA.java:1488-1513`): walk the sequence; give the integer-keyed elements the keys 0, 1, 2…
   in sequence order; string-keyed elements keep their keys; then `nextIndex` = number of integer-keyed
   elements. Performed by `unshift`, `insert` (except the push case), `remove`, `pop`, `shift`,
   `reverse`, `sort` with orders 0/1/2, `arraySort` when the keys were 0..n−1 (§8.3). **Not** performed
   by `removeKey`, `removeElement`, `assocReverse`, `assocSort`, `keySort`, element writes.
5. Reading a missing key yields `null` with no error (any key, negative included); **writing any key
   creates it** (appended at the end of the sequence). There is no out-of-bounds error in v1–3, even
   in strict mode (`LeekArrayAccess.java:432,520`). conf: `var a = [] a[100] = true` → `[100 : true]`;
   `var a = [1, 2, 3] return a[-100] = 12` → `12` (1–3).
6. **Compound assignment / increment on an element** (`a[k] += v`, `a[k]++`, …) gets or creates the
   element (initial value null) then applies the operator to its cell (`LA.java:381-452`). conf:
   `var a = [] a[0] -= 1` → `[-1]`; `global r = [] return r[5] += 12` → `12` (1–3). Note: `a[k] /= 0`
   on an element follows the v2+ IEEE rule even in v1 (oracle `[1,2,3]; a[0] /= 0` → `[∞, 2, 3]` in v1).
7. Truthiness: a legacy array is true iff non-empty (`AI.java:1344-1345`). `count`/`size` = number of
   elements.

### 3.2 Indexing other values

| `x[i]` where x is | v1 | v2 | v3 |
|---|---|---|---|
| legacy array | element or null | same | same |
| string literal | **null** | char | char |
| string in a variable | char | char | char |
| number, boolean, null, … | null, no log | null, no log | null + log `VALUE_IS_NOT_AN_ARRAY [x]` (`C(10 000)`) |

`AI.java:3712-3716`, `:3755-3765` (and the `put_*` variants, `:3010…3659`: `if version >= 3` log).
oracle: `return 'abc'[1]` → v1 `null`, v2+ `"b"`; `var s = 'abc'; return s[1]` → `"b"` (v1–4);
`var x = 5; return x[0]` → v1–2 `null` (ops 1), v3 `null` + log (ops 10004). conf:
`testValueIsNotAnArrayLog`. **Open:** the v1 string-literal case comes from the v1 cell path (only
legacy arrays have element cells, `AI.java:3755-3760`); other non-variable string expressions were not
enumerated.

### 3.3 Equality involving legacy arrays (loose `eq`)

Used by v1–3 `==`/`!=` (§5.3). `LA.java:509-530,1739-1763`, `AI.java:1125-1246`:

1. Array vs array: same size; then, pairing elements in **sequence order**, keys must be Java-equal
   (integer vs string never equal) and values loosely equal. Cost `C(1)`, then `C(n)` if sizes match and
   n > 0.
2. Array of size 1 vs a non-array `y`: compare its only value with `y` loosely — except `[null] == null`,
   which is **true in v1 and false in v2–3** (`LA.java:513-516`). conf: `[null] == null` → `true` (v1).
3. Otherwise array vs boolean: `bool(array) == y`. Array vs string: `"false"` ⇔ array is falsy, `"true"`
   ⇔ truthy, `""` ⇔ empty; when the string is on the **left**, `""`/`"false"` ⇔ empty, and for a size-1
   array or `"true"` the first value is compared with the string (`AI.java:1238-1242`). Array vs number:
   true iff the array is empty and the number's `intValue` is 0. Anything else false.
   oracle: `[0] == false` → `true`; `[1,2] == true` → `true`; `'a' == ['a']` → `true`;
   `'true' == [1,2]` → `true`; `[] == null` → `false` (v1–3; all `false` in v4 with warnings).
   conf: `0 == []`, `0 == [0]`, `false == [0]`, `true == [1, 2, 3]` → `true` (1–3).

### 3.4 Ordering

`<`, `>`, … on arrays compare `real(array)` = element count, as in v4 (`semantics §4.9`).
`sort`/`arraySort`/`arrayMin`/`arrayMax` orders: §8.3.

### 3.5 Concatenation `+`

`AI.java:1733-1755,1781-1791`:
* array + array → new legacy array: elements of the left then of the right; a **string-keyed** element
  is set by key (a later equal key overwrites the value in place), every other element is **pushed**
  (renumbered). Cost `C(2·(n₁+n₂))` plus element creation.
* array + x → copy of the array (same rule) then `push(x)`; x + array → `push(x)` then the array.
oracle: `['a': 1] + ['a': 2, 'b': 3]` → v1–3 `["a" : 2, "b" : 3]` (v4 map merge keeps the left:
`["a" : 1, "b" : 3]`); `[1] + null` → `[1, null]`. conf: `<1> + [2]` → `[<1>, 2]` (1–3).
* `x += y` with x a legacy array **local** extends it in place (`LA.java:532-551`): array argument →
  each element of y: string key → set by key; class-instance key → set under its string form; other →
  push; non-array y → push. On other targets (global, element, field, captured variable) `+=` builds a
  new array like `+` (`AI.java:1894-1904`, same as v4). oracle: `var a = [1]; var h = a; a += [2]; return h`
  → v2–3 `[1, 2]` (v1 `[1]` because `var h = a` copied, §4); `global g = [1]; var h = g; g += [2];
  return h` → `[1]` (v1–4).

### 3.6 `in` operator

`x in arr` on a legacy array searches the **values** with strict equality (`LA.java:743-745` →
`search`), unlike v4 maps which test keys. oracle: `var a = ['k': 1]; return ['k' in a, 1 in a]` →
v1–3 `[false, true]`, v4 `[true, false]`; `'1' in [1, 2]` → `false` (all).

### 3.7 Iteration

`for (v in a)` / `for (k : v in a)` walk the sequence with a live linked-list iterator
(`LA.java:45-101`): elements appended during the loop are visited (oracle: pushing 9 while iterating
`[1, 2, 3]` visits `[1, 2, 3, 9]`), removed elements are skipped if not yet reached; no
concurrent-modification error. Keys are delivered as stored (integers or strings). Non-iterable value:
v1 silently skips the loop (no log, no charge); v2+ log `NOT_ITERABLE` (`AI.java:2296-2302`).
oracle: `for (var v in 5) …` → v1 ops 1, v2+ log + 10 000.

### 3.8 Printing

`LA.java:1669-1719`. Let *inOrder* = the keys are exactly 0, 1, …, n−1 in sequence order.
* inOrder: `[` + values joined by `, ` + `]` (empty array → `[]`).
* otherwise: `[` + `key : value` joined by `, ` + `]`.
* In `export` form keys and values are exported (strings quoted); in internal `string` form both are
  rendered raw (`string(['k': 'v'])` → `[k : v]`, v4 `["k" : "v"]`).
* Cycle/sharing: the array adds itself to the visited set; an element already visited prints `<...>`
  (same rule as v4 arrays, `semantics §5.3`). In v1 a self-insertion stores a copy, so cycles cannot be
  built (conf: `var a = [] push(a, a) return a` → v1 `[[]]`; `var a = [:] a[0] = a` → v1 `[[]]`, v2–3
  `[<...>]`).
* Charge `C(1 + 2n)` plus element renderings.

### 3.9 JSON

* `jsonEncode`: a legacy array that is not inOrder becomes a JSON object whose member names are the keys'
  Java `toString`, in sequence order; otherwise a JSON array (`LA.java:561-588`). oracle:
  `jsonEncode(['b': 1, 0: 2])` → v1–3 `{"b":1,"0":2}` (v4 `{"0":2,"b":1}`).
* `jsonDecode`: JSON arrays → inOrder legacy arrays; JSON objects → legacy arrays with string keys in
  **sorted** key order (`LeekValueManager.java:85-98`). oracle: `typeOf(jsonDecode('{"a":1}'))` → v1–3
  `4`, v4 `7`. conf: `jsonDecode('{"c":1,"b":2,"a":3}')` → `["a" : 3, "b" : 2, "c" : 1]` (1–3).

### 3.10 RAM

`LA.java:29-32,1537-1541,1614-1617`: an empty legacy array costs 6 RAM units (48 bytes), each element 12
units (96 bytes), allocated before the element is created and released when it is removed. conf (1–3):
`var a = []` → +48 bytes; `[1, 2, 3]` → +336; `push` → +96; `remove`/`removeElement` → −96;
`a['y'] = 2` on a new key → +96, overwriting an existing key → 0.

---

## 4. Version 1 storage model (cells and copies)

In v1 every **variable** (local, parameter, global, foreach variable, captured variable) and every
**legacy-array element** holds its value in a **cell** (`Box`; `LeekVariable.java:110,117`,
`LeekVariableDeclarationInstruction.java:54,61`, `MainLeekBlock.java:1054-1058`). Arrays are mutable
objects; v1 obtains value semantics by **copying when a value read from a cell is stored into another
cell**. The copy is `clone(v)` = `LeekOperations.clone(v, 1)` which, for a legacy array in v1, clones
every element recursively — i.e. a **deep copy** of nested legacy arrays (`LA.java:350-369`,
`LeekOperations.java:44-60`); numbers, strings, booleans, null, intervals and functions are shared
(immutable). Sets are copied one level.

### 4.1 Expression results

An expression evaluated in a storing context yields either a **cell** or a **plain value**:

* a variable, a global, an element access `a[k]` → its cell (an element access on a missing key yields a
  fresh unattached empty cell; `AI.java:3755-3760`);
* `@e` → the **plain value** of `e` (the reference operator just reads; `LeekExpression.java:1179-1183`);
* a call to a user function → whatever the callee's `return` produced (§4.4);
* everything else (literals, operators, system calls) → a plain value.

### 4.2 What copies, what shares (v1)

"Copy" = the stored value is `clone(value)`; "share" = the same array object is stored.

| Construct | Behaviour | Source |
|---|---|---|
| `var x = e`, e a cell (variable, element, call returning a cell) | **copy** | `LeekVariableDeclarationInstruction.java:166-202`, `Box.java:29-38` |
| `var x = @e` | share (new cell holding e's value) | same |
| `var x = e`, e a plain value | store as is | same |
| `x = e` / `x = @e`, x a non-captured local or parameter | **share** (no copy even if e is a cell) | `LeekVariable.java:1489-1492,1529-1533` |
| `g = e`, g a global, e a cell | **copy** | `LeekVariable.java:1524-1528` |
| `g = @e`, g a global | share | `LeekVariable.java:1467-1470` |
| `x = e`, x a captured variable (lives in a wrapper) | share the value (cell's content replaced) | `LeekVariable.java:1529-1533` |
| `x = @e`, x captured, e a cell | **alias**: x's wrapper now points to e's cell; later writes to either are seen by both | `LeekVariable.java:1475-1488`, `Wrapper.java:25-43` |
| `global g = e` (first execution) | copy if e is a cell | `LeekGlobalDeclarationInstruction.java:120-125` |
| `a[k] = e` (also `= @e`) | **always copy** | `LA.java:371-379` |
| `push(a, v)`, `unshift`, `fill`, `pushAll` (each value) | **always copy** | `LA.java:1075-1121,1215-1225` |
| `insert(a, v, p)` | share, except when p ≥ count (falls back to `push` → copy) | `LA.java:1161-1192` |
| array literal elements `[e, k: e]` | share | `LA.java:327-348` |
| `a + b`, `arrayConcat`, `+=` on arrays | elements copied (read through the iterator, v1 clones) | `LA.java:78-84`, `AI.java:1781-1791` |
| `for (v in a)`, `for (k : v in a)` (with or without `@`) | share each element value; assigning v never writes back | `ForeachBlock.java:231-237`, `ForeachKeyBlock.java:247-271` |
| parameter `p` (named or anonymous function) | **copy** of the argument | `FunctionBlock.java:677-683`, `AnonymousFunctionBlock.java:155-162` |
| parameter `@p`, argument a cell | **alias** of the caller's cell (variable or element) | `FunctionBlock.java:669-675` |
| parameter `@p`, argument a plain value | new cell, no copy | same |
| `return e`, e a cell | returns the cell itself | `LeekReturnInstruction.java:193-195` |
| `return @e` / `return <plain>` | returns the plain value | same |
| `clone(v)` / `clone(v, d)` | deep for legacy arrays whatever `d` (≥ 1) | `LA.java:361-365` |

oracle (v1 unless stated; the v2 result shows reference semantics):

| snippet | v1 | v2 |
|---|---|---|
| `var a = [1, 2, 3] var b = a push(b, 4) return a` (conf) | `[1, 2, 3]` | `[1, 2, 3, 4]` |
| `var a = [1]; var b; b = a; push(b, 2); return [a, b]` | `[[1, 2], <...>]` | same |
| `global g; var a = [1]; g = a; push(g, 2); return a` | `[1]` | `[1, 2]` |
| `global g; var a = [1]; g = @a; push(g, 2); return a` | `[1, 2]` | — |
| `var a = [1]; var t = []; t[0] = @a; push(a, 2); return t` | `[[1]]` | `[[1, 2]]` |
| `var a = [1]; var t = [a]; push(a, 2); return t` | `[[1, 2]]` | same |
| `var t = [[1]]; var u = t[0]; push(u, 5); return t` | `[[1]]` | `[[1, 5]]` |
| `var t = [[1]]; var u = @t[0]; push(u, 5); return t` | `[[1, 5]]` | same |
| `var t = [[1]]; push(t[0], 5); return t` | `[[1, 5]]` | same |
| `var t = [[1], [2]]; for (var v in t) { push(v, 0) } return t` | `[[1, 0], [2, 0]]` | same |
| `var t = [1, 2]; for (var @v in t) { v = 0 } return t` | `[1, 2]` | same |
| `var a = [[1]]; var b = clone(a, 1); push(b[0], 2); return a` | `[[1]]` | `[[1, 2]]` |
| `var a = 1; var b = 0; var g = function() { return b }; b = @a; a = 7; return g()` | `7` | `1` |
| `… b = a; a = 7; return g()` (same, without `@`) | `1` | `1` |
| `function f(x) { push(x, 1); return x } var a = []; var b = f(a); return [a, b]` | `[[], [1]]` | `[[1], <...>]` |
| `function f(@x) { x = 5 } var t = [1, 2]; f(t[0]); return t` | `[5, 2]` | `[1, 2]` |
| `global g = [1]; function f() { return g } var b = f(); push(b, 2); return g` | `[1]` | `[1, 2]` |
| `… var b; b = f(); push(b, 2); return g` | `[1, 2]` | same |
| `… function f() { return @g } var b = f(); …` | `[1, 2]` | — |

conf (v1): `testArray_and_references`, `testFunction_with_references`, `testReturn_reference`,
`testKnapsack_variants`, `testV1_untypedBoxVariables`, `testCapture_argument`, `testMisc`
(`function push_to_array(array) { return function(element) { push(array, element) } } …` → `[]`).

### 4.3 References through callbacks

Legacy higher-order functions pass the **element cells** to v1 callbacks for `arrayMap`, `arrayFilter`,
`arrayIter`, `arrayPartition` (`LA.java:1256-1442`, `getValueBox`); a callback parameter declared `@`
therefore aliases the element, a plain parameter receives a copy. `arrayFoldLeft/Right`, `arraySort`
comparators and `arrayFlatten` pass plain values. oracle: `arrayIter(t, function(@v) { v = 0 })`,
`arrayMap(t, function(@v) { v = 0 })`, `arrayFilter(…)` all turn `[1, 2]` into `[0, 0]` in v1;
`arrayFoldLeft(t, function(@a, @v) { v = 0; return a }, 0)` leaves it unchanged. conf:
`testArray_iter`, `testArray_partition`, `testArray_filter_v1_0`, `testFunction_with_references`.

### 4.4 Function results in v1

A user function returns its `return` expression as a cell when that expression is a cell (variable,
global, element) and as a plain value otherwise (`LeekReturnInstruction.java:193-195,231-233`). The caller
then applies §4.2: `var b = f()` copies a returned cell, `b = f()` shares it, `f()` used in an operator
or as a system-function argument reads its value. Exception: if the function has a declared return
type whose Java form is not `Object` (e.g. `=> integer`), the value is converted and returned plain
(`:245-250`). conf: `testV1_typedReturn` (v1). **Open:** `function f() => string { return 5 }` fails
with an internal `COMPILE_JAVA` exception in v1 (oracle) instead of the v2+ `IMPOSSIBLE_CAST`.

### 4.5 Other v1 cell effects

* Captured variables: a closure shares the cell (wrapper) of the variable; captured parameters get a
  fresh wrapper around a copy (or the caller's cell for `@`) (`FunctionBlock.java:656-663`).
  conf: `function f(a = 5) { var g = function() { a = 9 }; g(); return a } return [f(), f(7)]` → `[9, 9]`.
* Increments and compound assignments act on the cell in place (`Box.java:80-…`).
* Default parameter values are stored in plain cells (`FunctionBlock.java:425-427`, `:705-710`).
* `[e₁, e₂]` literals with `@eᵢ` are the same as without (conf `[@3, @4, @5]` → `[3, 4, 5]`).

### 4.6 Typed variables in v1

Typed locals are cells too. Without an initialiser a typed local holds **null** in v1 (v2+: the type's
default value, e.g. `[]` for `Array`, `<>` for `Set`) (oracle: `Array a; return a` → v1 `null`, v2+ `[]`;
`Array a; a[3] = 1` → v1 exception `IMPOSSIBLE_CAST`, v2–3 `[3 : 1]`). A `Map`-typed variable or global
in v1 → `IMPOSSIBLE_CAST` on use (conf `global Map m m['a'] = 7`, v1).

---

## 5. Semantics differences

### 5.1 Printing of reals (v1)

`AI.java:2153-2163`. v2+: `semantics §5.2` (`Double.toString`, `∞`, `-∞`, `NaN`). **v1**: Java
`java.text.DecimalFormat` built with the JVM default locale and `minimumFractionDigits = 0`, i.e. the
locale's default number pattern (`#,##0.###`):

1. At most **3 fraction digits**, trailing zeros removed; no fraction part when it rounds to 0
   (`5.0` → `5`, `1.5e-3` → `0,002`, `1e-10` → `0`, `-1e-10` → `-0`).
2. **Grouping** of the integer part by 3 digits; **no scientific notation**: large values print all
   integer digits, the digits beyond the shortest-representation significand being zeros
   (`1e20` → `100 000 000 000 000 000 000`, `2.0 ** 70` → `1 180 591 620 717 411 300 000`,
   `12345678901234567890.0` → `12 345 678 901 234 567 000`).
3. Separators of the reference locale **fr_FR** (official tests and oracle, JDK ≥ 13 CLDR data): decimal
   separator `,`, grouping separator U+202F NARROW NO-BREAK SPACE, minus sign ASCII `-`. Negative zero
   prints `-0`. NaN → `NaN`, ±∞ → `∞` / `-∞`.
4. Rounding mode HALF_EVEN applied by the JDK `DigitList` to the digits produced by
   `FloatingDecimal` (shortest round-trip digits). Non-tie cases round to nearest; when the shortest
   digits end with a `5` exactly at the 4th fraction digit, the JDK decides with its internal "digits
   were rounded up" / "exact" flags (`DigitList.shouldRoundUp`).
   oracle (v1): `0.0005 → 0,001`, `0.0015 → 0,002`, `0.0025 → 0,003`, `0.0035 → 0,004`,
   `0.0045 → 0,004`, `0.0625 → 0,062`, `0.1875 → 0,188`, `1.0005 → 1`, `2.0005 → 2,001`,
   `3.0005 → 3,001`, `9.9995 → 9,999`, `10.0005 → 10,001`, `99.9995 → 99,999`, `100.0005 → 100,001`,
   `999.9995 → 1 000`, `1.0015 → 1,002`, `0.9995 → 1`.
   **Open:** most ties follow "round up iff the exact binary value is above the tie, half-even when
   exact", but `3.0005`, `10.0005` and `999.9995` (binary values below the tie) round **up**. An exact
   reimplementation must port the JDK's `FloatingDecimal` digit generation flags and
   `DigitList.shouldRoundUp(HALF_EVEN)`; a table-free approximation will differ on such ties.
5. Where it applies: every real → text conversion in v1 — `export` (returned values, array
   elements), internal `string` (`+` concatenation, `debug`, `join`, `string()`), map keys. Integers are
   unaffected (`Long.toString`, no grouping: `0x7fffffffffffffff` → `9223372036854775807`).
   conf: `return 1e+3` → `1 000`, `[1.21, -5, 4.55]` → `[1,21, -5, 4,55]`, `'' + y` with `y = -0.5` →
   `"-0,5"`, `return PI` → `3,142`, `return -0.0` → `-0`.
6. **Open:** the live game server's locale is not known; fr_FR is the reference because the official
   tests expect it. Charge `U(3)` per real conversion in all versions.

### 5.2 Text conversion of containers and `string()`

* The built-in `string(x)`: v1–3 render non-strings with the **internal** `string` form (strings inside
  containers and objects unquoted), v4 with `export` (`ValueClass.java:15-22`). oracle:
  `string([1, 'a', [2], null, true])` → v1–3 `"[1, a, [2], null, true]"`, v4 `"[1, "a", [2], null, true]"`;
  `string({a: 1, b: 'x'})` → v2–3 `"{a: 1, b: x}"`. conf: `testString_string` (1–3).
* `debug(v)` and `'' + v` use the internal form in all versions; for legacy arrays this form leaves
  string elements and keys unquoted (v4 arrays always quote): `debug([1.5, 'x'])` → v1 `[1,5, x]`,
  v2–3 `[1.5, x]`, v4 `[1.5, "x"]` (oracle).

### 5.3 Equality

* v1–3 `==` / `!=` = loose `eq` / its negation (`AI.java:1125-1246`, full table `semantics §4.10`),
  with the legacy-array rules of §3.3. `===` / `!==` = strict `equals_equals` in every version.
  Consequences (conf `testOperator_EqualsEquals`, 1–3): `true == 'lama'`, `0 == ''`, `0 == 'false'`,
  `'1' == 1`, `10.8 == '10.8'`, `12 == true`, `12 == [12]`, `false == []` are all `true`;
  `null == 0`, `null == false` are `false`. oracle: `var f = function() {}; return f == true` → v1–3
  `true`, v4 `false`.
* String/number loose comparison parses the string: `"1e1" == 10`, `" 12" == 12`, `12.0 == " 12 "` are
  `true` in v1–2 (conf `stringToNumberConversions`, 1–2; the v3 behaviour is the same — **Open:** the
  conformance range stops at v2 without a v3 counter-case; oracle `'1.0' == 1` → `true` in v1–3).
* `switch` (v3) compares with loose `eq`, as in v4 (oracle: `switch ('1') { case 1: … }` matches).
* Charges: `eq` charges `C(min(len₁, len₂))` for string/string and `C(len)` when a number is compared
  with a non-trivial string (`operations` table "Loose equality"); so v1–3 `==` on strings is not
  free (oracle `var a = 'abc' == 'abd'` → v1–3 ops 5, v4 ops 2).

### 5.4 Arithmetic

| Operation | v1 | v2–v3 (= v4) | Source |
|---|---|---|---|
| `x / y` (any static types) | `real(y) == 0` → log `DIVISION_BY_ZERO` (`C(10 000)`), result **null**; else `real(x)/real(y)` | IEEE | `AI.java:1821-1828`, `LeekExpression.java:741-743` |
| `x /= y` on a variable | same (`div_eq_v1`) | IEEE | `LeekVariable.java:956` |
| `a[k] /= y` on an element | IEEE (no v1 check) | IEEE | oracle |
| `x % y` dynamic, integer path, `longint(y) == 0` | log `DIVISION_BY_ZERO`, null | fatal `ArithmeticException` (UNKNOWN_ERROR) | `AI.java:1839-1854` |
| `x %= 0` on a variable | log, null | fatal | oracle |
| `5 % 0`, `5 \ 0` with constant/integer-typed operands | fatal (UNKNOWN_ERROR) in **all** versions | | oracle |
| real `%` by 0 | NaN (all versions) | | |

* Static type of `x / y` is `real` from v2 and `any` in v1 (`LeekExpression.java:1791-1792`), because the
  v1 result may be null.
* oracle: `return [1/0, -1/0, 0/0]` → v1 `[null, null, null]` + 3 logs (ops 30031), v2+ `[∞, -∞, NaN]`;
  `-(1.0/0.0)` → v1 `0` (minus null); `var z = 0; return 5 % z` → v1 null + log, v2+ exception.
  conf: `8 / 0` → `null`, `8 / null` → `null`, `null / 5` → `0` (v1).
* `^=` in v1 is **power-assign** (`x = x ** y`, +7 ops); v2+ bitwise xor-assign. oracle:
  `var x = 1.5; x ^= 2` → v1 `2,25`, v2+ `3`. conf: `var a = 5 a ^= 2` → `25` (v1).
* Integer overflow, `**` saturation, bit operators, shifts: identical in all versions (oracle:
  `9223372036854775807 + 1`, `3 ** 40`, `1 << 65`, `-8 >>> 1`).

### 5.5 Truthiness, ordering, conversions

Identical to v4 (`semantics §3, §4.9`) once legacy arrays are mapped to "array" (truthy iff non-empty,
`real()` = size). oracle: `[!!'', !!'0', !!'a', !![], !![0], !!0.0, !!null, !!'false']` →
`[false, false, true, false, true, false, false, false]` in v1–4; `'abc' < 'abd'` → `false`,
`'b' < 'aa'` → `true` (length comparison) in v1–4.

### 5.6 Control flow

* Constant folding of `if` exists in all versions (conf `if (true) { return 1 } return 2` → ops 0, v1).
* **Call elimination** (a call to a user function whose body is empty or constant is removed) is
  **v2+ only** (`LeekFunctionCall.java:556,573`, `FunctionBlock.java:856`, `ClassMethodBlock.java:346`).
  conf: `function two() { return 2 } return two()` → ops 1 (v1), 0 (v2+).
* A program without `return` yields the value of its last expression statement in every version
  (oracle `1 + 1` → `2` in v1–4; conf `var added = [] added[1] = true;` → `true`, v1).
* `for … in` over legacy arrays: §3.7; v1 foreach variables are cells (§4.2).

### 5.7 Functions

* v1 parameter binding and returns: §4. v2+: plain parameters receive the argument (shared); a **named**
  function's `@p` parameter receives a one-level copy of a container argument (all versions ≥ 2,
  `FunctionBlock.java:669-675`; oracle `function f(@x) { push(x, 3) } var a = []; f(a); return a` → v2–4
  `[]`, v1 `[3]`); an anonymous function's `@p` does not copy (oracle → `[1]` in v1–4).
* System functions as values, `arrayMap(a, sqrt)`, wrong arity through a function value: as v4
  (conf: `[cos][0]()` → `null` in v1).
* Arity of system calls: §1.6.

### 5.8 Globals

v1: each global is a cell created when the AI object is built (holding null) and replaced by a new cell
on the first execution of its declaration (`LeekGlobalDeclarationInstruction.java:120-125`,
`MainLeekBlock.java:1054-1058`); the declaration copies a cell initialiser (§4.2). Reads and writes go
through the cell. v2+: plain fields (`semantics §1`). Initialisation-once semantics are identical.

### 5.9 Classes and objects (v2–v3)

Classes, objects, `this`, `super`, `new`, `instanceof`, static members, visibility: as v4, except:

1. **Built-in class names** usable in code (`MainLeekBlock.java:130-196`): v2 only `Class` (fields
   `name super fields staticFields methods staticMethods`); v3 adds `Value Null Boolean Integer Real
   BigInteger Number Array Interval Set String Object Function JSON System` — **not `Map`** (v4). The
   runtime class values exist in v2 even though their names are not usable: `[1, 2].class` →
   `<class Array>` in v2 (oracle). In v2 a user class may be named `Array` (conf `class Array {}`, v2).
2. `Array` in v1–3 is the legacy-array class: `new Array()` (v3) builds an empty legacy array
   (`LeekExpression.java:1085-1092`); `x instanceof Array` is true for legacy arrays (oracle, v3).
   conf: `var a = new Array a[100] = true return a` → `[100 : true]` (v3).
3. Name lists returned by classes (`A.methods`, `A.fields`, …) and `Object.keys()`/`values()` are
   legacy arrays (`ClassLeekValue.java:654-659`, `ObjectLeekValue.java:386-393`); in v1–3 `keys()`
   charges only the legacy element creations (no extra `C(1 + n)`). conf: `A.methods` RAM 240 (2–3).
4. Duplicate methods/constructors with overlapping arity: warnings (§1.6); the first declaration is
   kept for dispatch (oracle `class A { m() { return 1 } m(a) { return 2 } } new A().m()` → `1`).
5. `final` fields work in v2 although `final` is a keyword only from v3 (`syntax §4.10`).
6. Object/instance printing: internal vs export difference of §5.2.

### 5.10 Runtime errors that differ

| Situation | v1 | v2 | v3 | v4 |
|---|---|---|---|---|
| division by zero `/`, variable `/=`, dynamic `%` | log `DIVISION_BY_ZERO`, null | IEEE / fatal `%` | same as v2 | same |
| indexing a non-container | null | null | log `VALUE_IS_NOT_AN_ARRAY` | log |
| element read/write out of range | none (keys created) | none | none | `ARRAY_OUT_OF_BOUND` |
| `remove`, `pop`, `shift`, `insert` out of range | silent null / no-op | same | same | `ARRAY_OUT_OF_BOUND` |
| foreach on non-iterable | silent | log `NOT_ITERABLE` | log | log |
| wrong-type argument for an `Array` parameter | log `WRONG_ARGUMENT_TYPE […, "Array (V1-3)"]`, **empty legacy array substituted** | same | same | log + substitution only for system functions; user typed parameters throw `IMPOSSIBLE_CAST` |

`AI.java:4336-4342` (`toLegacyArray`). oracle: `function f(Array a) { return a } return f(5)` →
v1–3 `[]` + log, v4 log + `IMPOSSIBLE_CAST`; `f([1: 2])` → v1–3 `[1 : 2]` (a key/value legacy array is
an `Array`). conf: `count('hello')` → `0` (1–3).

---

## 6. Typing and analysis differences

1. Types are analysed in every version; `Map` is a valid **type** name in v1–3 declarations although no
   value of that type can be written literally. `Map m = [:]` → `ASSIGNMENT_INCOMPATIBLE_TYPE [[:], Array, m,
   Map]` in v1–3 (oracle).
2. v2–3: a `Map`-typed variable without initialiser starts as a **v4 map** (`[:]`, `typeOf` 8), and
   writes on it behave as v4 maps; legacy functions then reject it (`WRONG_ARGUMENT_TYPE … "Array
   (V1-3)"`, substituted empty array). oracle: `Map m; m[1] = 2; return [m, typeOf(m), count(m)]` → v2–3
   `[[1 : 2], 8, 0]` + log. **Open:** looks accidental; implement as observed.
3. Element types of `[…]` literals are `Array` (not `Map<…>`) in v1–3 analysis messages (oracle
   `UNKNOWN_OPERATOR [-, Array, integer]` vs v4 `Array<integer>`).
4. Function-call argument conversion: v1–3 call system functions through the generic runtime wrapper
   that converts at run time (`LeekFunctionCall.java:502`, `GenericFunctions.java:150-183`); an `Array`
   parameter converts with `toLegacyArray` (§5.10); a function returning `Array` calls the `_v1_3`
   implementation returning a legacy array (`GenericFunctions.java:163`, `JavaWriter.java:1035`).
5. `5 is integer` / `x is Type`: `integer` is not a value in any version ≤ 4 (oracle
   `UNKNOWN_VARIABLE_OR_FUNCTION`).

---

## 7. Operation counting and RAM

Base rules: `operations.md`. Differences:

### 7.1 v1 cells

| Item | v1 charge | v2+ | Source |
|---|---|---|---|
| `var x = e` | cell creation `C(1)` then `C(cost(e))` if > 0; plus the copy if e is a cell | `P(e, 1 + cost(e))` | `Box.java:29-43` |
| parameter (named or anonymous) | cell `C(1)` + copy of the argument (unless `@`) | free unless captured | `FunctionBlock.java:641-700` |
| global first initialisation | cell `C(1)` then `C(cost(e))` (no extra `C(1)`) | `P(e, cost(e))` then `C(1)` | `LeekGlobalDeclarationInstruction.java:109-131` |
| foreach value variable, per element | +`C(1)` unless declared `@` | — | `ForeachBlock.java:232-237` |
| foreach key variable, per element (key/value form) | +`C(1)` unless declared `@` and not captured; the value variable likewise | — | `ForeachKeyBlock.java:247-271` |
| copy of a legacy array (each level) | `C(1 + 2n)` + new table `U(max(8, n)/5)` + per element lookup `U(2)` and creation `C(1) + U(2 + ⌊⌊√size⌋/3⌋)` | — | `LeekOperations.java:56-60`, `LA.java:350-369` |

oracle (ops): `function f(x) { return x } f(1); return 0` → v1 2, v2+ 1;
`var f = function(x) { return x }; f(1); return 0` → v1 3, v2+ 2;
`for (var v in [1, 2]) {} return 0` → v1 16, v2–3 14; `for (var k : var v in [1, 2]) {} return 0` → v1 19,
v2–3 15; `var a = [1, 2, 3]; var b = a; return 0` → v1 41 (17 + 1 + 7 + 1 + 3×5), v2–3 18;
`var a = [[1, 2], [3]]; var b = a; return 0` → v1 71, v2–3 30.

### 7.2 Legacy arrays (v1–3)

`operations §3.7` applies to every legacy-array operation; the main contrasts with v4:
* literal: static cost Σ(2 + cost(eᵢ)) (key/value: Σ(2 + cost(k) + cost(v))) charged by the enclosing
  statement, plus table pre-sizing `U(max(8, k)/5)` and per element `C(1) + U(2 + ⌊⌊√size⌋/3⌋)`
  (key/value literals add a lookup `U(2)` per element). oracle: `var a = [1, 2, 3]; return 0` → 17
  (v4: 7); `var a = ['a': 1, 'b': 2]; return 0` → 16 (v4: 5).
* every read and write pays a lookup `U(2)` (oracle `var b = a[1]` → +3 over the literal);
  creating a key adds the creation charge (oracle `a[7] = 5` → 23 vs `a[1] = 5` → 20).
* `push` in a loop: `var a = []; for (…100…) push(a, i)` → 980 (v4 503).
* library functions: `operations §3.7` list; `sort` `C(1 + ⌊5·n·ln n⌋)` (+ reindex `U(n)`).
* `arraySort` clones first (one level in v2–3, deep in v1) and charges `C(1 + ⌊5 n ln n⌋)` **twice**
  (once in `arraySort_v1_3`, once in the inner `sort`) (`LA.java:936-943`). oracle:
  `arraySort([3, 1, 2])` → 77 (v4 24).
* RAM: §3.10.

### 7.3 Other differences

* Loose `==`/`!=` string charges in v1–3 (§5.3).
* v1 division/modulo by zero: the log charges `C(10 000)` before logging (`operations §1.8`).
* v3+ `VALUE_IS_NOT_AN_ARRAY` and v2+ `NOT_ITERABLE` logs (`C(10 000)` each) do not exist in the
  earlier versions (§5.10).
* Call elimination v2+ only (§5.6).
* `^=` costs as `**=` (+7) in v1 (oracle `var x = 1; x ^= 2` → v1 8 ops, v2+ 2).
* `ObjectLeekValue.keys()/values()` (v2–3): no `C(1 + n)` (§5.9.3).
* Real → string: `U(3)` in all versions (same counter, different text).

---

## 8. Standard library

### 8.1 Availability

| Function(s) | v1–3 | v4 | Source |
|---|---|---|---|
| `randFloat(a, b)` | = `randReal` | `REMOVED_FUNCTION_REPLACEMENT [3, 4, randReal]` | `LeekFunctions.java:85` |
| `color(r, g, b)` | = `getColor` | `… [3, 4, getColor]` | `LeekFunctions.java:401` |
| `subArray(a, s, e)` | §8.4 | `… [3, 4, arraySlice]` | `LeekFunctions.java:207` |
| `removeKey(a, k)` | §8.2 | `… [3, 4, mapRemove]` | `LeekFunctions.java:300` |
| `assocReverse`, `assocSort`, `keySort` | §8.2–8.3 | `REMOVED_FUNCTION [3, 4]` | `LeekFunctions.java:214,292-299` |
| `bitCount trailingZeros bitLength setBit testBit leadingZeros bitReverse byteReverse rotateLeft rotateRight realBits bitsToReal isFinite isInfinite isNaN isPermutation` | `FUNCTION_NOT_AVAILABLE [4, v]` | yes | `LeekFunctions.java:96-140` |
| `arrayRemoveAll arraySlice arrayFind arraySome arrayEvery arrayGet arrayRandom arrayFrequencies arrayChunk arrayUnique arrayRotate arrayClear` | `FUNCTION_NOT_AVAILABLE` | yes | `LeekFunctions.java:178-255` |
| all `map*` functions (`mapSize` … `mapPutAll`) | `FUNCTION_NOT_AVAILABLE` | yes | `LeekFunctions.java:261-291` |
| `arrayToSet(a)` | registered, but compilation fails with an internal `COMPILE_JAVA` exception (no legacy implementation), whether it is called or used as a value; we report it as the compilation error `COMPILE_JAVA` (62) at the name | yes | oracle |
| everything else (math, string, set, interval, JSON, color, system, fight functions) | available | available | |

conf: `arrayGet`, `arrayRotate`, `mapClear`, `mapEvery`, `mapFill`, `mapFilter`, `mapFold`, `mapGet`,
`mapIsEmpty`, `mapKeySet`, `mapMerge`, `mapPut`, `mapRemoveAll`, `mapReplace`, `mapReplaceAll`,
`mapSome` → `FUNCTION_NOT_AVAILABLE` (1–3); `randFloat`, `subArray`, `assocReverse`, `assocSort`,
`keySort`, `removeKey` work (1–3). oracle: `arrayToSet([1, 2, 2])` → v1–3 `COMPILE_JAVA`.

General rule: any function whose declared result is an array returns a **legacy array** in v1–3
(`split`, `setToArray`, `intervalToArray`, `arrayMap`, `arrayFilter`, `arrayFlatten`, `arrayConcat`,
`arrayPartition`, `arraySort`, `subArray`, `jsonDecode` containers, fight functions returning arrays),
paying the legacy element-creation charges (`GenericFunctions.java:163`). Array arguments must be
legacy arrays (§5.10).

### 8.2 Element functions on legacy arrays

Positions are 0-based indexes in the **sequence**, not keys. `LA.java` lines in brackets.

* `count(a)`, `isEmpty(a)`: element count. Non-arrays: wrong-type log, treated as empty (all versions).
* `push(a, v)` [1075]: append with key `nextIndex` (v1 copies v). Returns null.
* `pushAll(a, b)` [1089]: push every value of b in sequence order (string keys of b are **not** kept).
  `C(1 + |b|)`.
* `unshift(a, v)` [1111]: insert at the front with key 0, then reindex. `C(1 + n)`.
  oracle: `['k': 1, 5: 2]` → `[0 : 0, "k" : 1, 1 : 2]`.
* `insert(a, v, p)` [1161]: `p < 0` → nothing; `p ≥ count` → push; `p == 0` → as unshift; otherwise
  insert before the p-th element and reindex. `C(1 + max(0, count − p))`. oracle: `insert(a, 9, -1);
  insert(a, 8, 10)` on `[1, 2, 3]` → `[1, 2, 3, 8]` (v4 logs out-of-bounds instead).
* `remove(a, p)` [467,747]: remove the p-th element, reindex, return its value; `p ≥ count` or negative
  → null, nothing removed, no error. `C(1 + max(0, count − p − 1))`.
* `removeKey(a, k)` [473]: remove the element with key `transformKey(k)`; no reindex; returns null.
  `C(1 + n)`. conf: `[12 : 'a', 15: 'b']; removeKey(a, 12.12)` → `[15 : "b"]`.
* `removeElement(a, v)` [1040]: remove the first element whose value has the same type code as v and is
  loosely equal; no reindex. oracle: `[1, '1', 2]` minus `'1'` → `[0 : 1, 2 : 2]` (v4 `[1, 2]`).
* `pop(a)` [1247]: = `remove(a, count − 1)`: removes the last element **by position** (even if it has a
  string key), **reindexes**, returns it; empty → null. oracle: `[5: 'a', 7: 'b', 'k': 'c']` after `pop`
  → `["a", "b"]`; then `push` uses key 2.
* `shift(a)` [1251]: remove the first element, reindex, return it; empty → null. `C(1 + n)`.
  oracle: `['x': 1, 0: 5, 1: 6]` → `pop` 6, `shift` 1, remaining `[5]`.
* `fill(a, v[, n])` [1215]: for i in 0..n−1 (default n = count) `a[i] = v` (creating missing keys at
  the end; v1 copies), `C(3)` per index.
* `reverse(a)` [989]: reverse the sequence then reindex; `assocReverse(a)` [1016]: reverse keeping keys.
  conf: `[1, 2, 3]` → `[2 : 3, 1 : 2, 0 : 1]` (1–3).
* `search(a, v)` [700]: key of the first element **strictly** equal to v, else **null** (v4: −1).
  `search(a, v, start)` [725]: elements at positions ≥ start whose value has the same type code as v and
  is loosely equal; key or null. oracle: `[search([1,2,3], 5), search([1,'2'], 2), search([1,2,3], 2, 1),
  search([1,2,3], 1, 1)]` → v1–3 `[null, null, 1, null]`, v4 `[-1, -1, 1, -1]`. conf:
  `search(a, 'c')` on a string-keyed array → `"cle3"`.
* `inArray(a, v)` [684]: some value **loosely** equal (v4: strict). oracle `inArray([1, 2], '1')` → v1–3
  `true`, v4 `false`.
* `join(a, sep)` [484]: values in sequence order through internal `string` (v1 locale reals:
  `"1-a-2,5"`).
* `sum`, `average` [1227-1245]: over `real(value)`; `average` of an empty array (or a sum of 0) is 0.0.
  Result printing: v1 `3,5`, v2–3 `3.5`; conf `average([0: 2, 'a': 4, 'test': 6])` → v1 `4`, v2–3 `4.0`.
* `arrayMin`, `arrayMax` [798-825]: v4 ordering of `semantics §7.5`; result passed through `clone`
  (deep for legacy arrays in v1). conf: `arrayMin([560 : null, …, 601 : 15, …])` → `null`.

### 8.3 Sorting

`sort(a[, order])` [842-885]: charge `C(1 + ⌊5·n·ln n⌋)` (n = 0 → `C(1)`), then by `order`:

| order | effect |
|---|---|
| 0 `SORT_ASC` (default) | ascending by value, reindex |
| 1 `SORT_DESC` | descending by value, reindex |
| 2 | shuffle (seeded from the fight RNG: `Collections.shuffle` with `new Random(rand.getInt(0, 2³¹−2))`, `stdlib §1.11`), reindex |
| 3 | ascending by value, keep keys (= `assocSort`) |
| 4 and any other value except 5, 6 | descending by value, keep keys |
| 5 / 6 | ascending / descending by key (= `keySort`), keep keys |

oracle: `sort([3, 1, 2], 7)` → `[0 : 3, 2 : 2, 1 : 1]` (v4 ascending). Sorting uses Java's stable
`Collections.sort` (TimSort).

**Value order** (`LA.java:103-197`):
* **v1** type rank (`LeekValueManager.java:159-170`): number 1 < boolean 2 < array 3 < **null 4** <
  string 5 < function 6 < class 7 < object 8 < set 9 < interval 10. Same rank: integers by i64, other
  numbers by double; booleans false < true; strings by UTF-16 `compareTo`; arrays by size; others equal.
* **v2–3**: the v4 type order (`semantics §7.5`): null < number < boolean < string < array < …, same
  within-rank rules.
* Descending reverses the comparison (stable for equal elements).
oracle: `sort(['b', 'a', 1, null, true, [1], 2.5])` → v1 `[1, 2,5, true, [1], null, "a", "b"]`,
v2–4 `[null, 1, 2.5, true, "a", "b", [1]]`. conf: `testArray_sort` (v1, nulls last),
`testAssocSort_legacy` (v1 vs v2–3 null placement).

**Key order** (`LA.java:199-231`): string vs string by `compareTo`; integer vs integer numerically;
integer before string. `keySort(a[, o])`: o = 1 descending, anything else ascending. `assocSort(a[, o])`:
o = 0 ascending, anything else descending.

`arraySort(a)` [936]: charge as above, clone (§7.2), `sort` ascending (reindexed). `arraySort(a, f)`
[945-982]: by the **declared parameter count** of f: 2 → `f(v₁, v₂)`; 4 → `f(k₁, v₁, k₂, v₂)`; other →
returns **null** (no sorting). The comparator result goes through to-i32 (`0.5` → 0, so the order is
kept). The clone is reindexed after sorting only if its keys were exactly 0..n−1 in order.
conf: `arraySort([2:0, 1:1, 0:2], function(k1, v1, k2, v2) …)` → keys kept; oracle
`arraySort(a, function(x) { return 0 })` → `null` in v1–3 (v4 returns the array).

### 8.4 Higher-order and slicing functions (v1–3)

Callbacks are dispatched on their **declared** parameter count (`LA.java:1256-1442`); keys are passed
as stored; in v1 element values are passed as cells (§4.3).

| Function | arity → call | result | v1 / v2–3 difference |
|---|---|---|---|
| `arrayMap(a, f)` | ≥ 2 → `f(key, value)`, else `f(value)` | new array, **same keys** | v1: result element takes the callback's return *by reference* (`setRef`) |
| `arrayFilter(a, f)` | 1 → `f(value)`, 2 → `f(key, value)`, other → empty array | kept values | v1 keeps the original keys (`[5 : 6, 6 : 7, …]`); v2–3 push (reindexed) |
| `arrayIter(a, f)` | 1 / 2 as filter; other → nothing | null | |
| `arrayPartition(a, f)` | 1 / 2; other → **empty array** | `[accepted, rejected]`, both keeping keys | |
| `arrayFoldLeft(a, f, init)` | `acc = f(acc, value)` | acc | `acc` starts as `clone(init)` |
| `arrayFoldRight(a, f, init)` | `acc = f(value, acc)` from the end | acc | same |
| `arrayFlatten(a[, d=1])` | — | values pushed; recursion into legacy arrays while depth > 0; `C(1 + 2n)` per array visited | v1: self-containing input impossible (copy) |
| `arrayConcat(a, b)` | — | `a + b` (§3.5) | |
| `subArray(a, s, e)` | — | elements at positions s..e **inclusive**, values copied, pushed; null if `s < 0`, `e < s` or `e ≥ count`; `C(1 + max(0, e − s))` + `C(1)` per element | removed in v4 |

oracle: `arrayMap([1, 2], function(k, v) { return k })` → v1–3 `[0, 1]` (v4 `[1, 2]`, v4 passes
`(value, index, array)`); `arrayFilter([1, 2, 3], function(a, b, c) { return true })` → v1–3 `[]`
(v4 `[1, 2, 3]`); `arrayPartition(…3-ary…)` → v1–3 `[]`; `arrayIter(…3-ary…)` calls nothing;
`subArray([1, 2, 3, 4], 1, 2)` → `[2, 3]`; `subArray([1, 2], 1, 5)` → `null`.
conf: `testArray_filter_v1_0` (v1), `testArray_filter_v1_1` (2–3), `testArray_partition`,
`testMapMap`, `testArray_subArray_Divide_arraySlice`, `testStaticMethodReference_higherOrder`
(`arrayMap([1, 2, 3], A.m2)` with a 2-ary static method → `f(key, value)` → `[1, 12, 23]`).

### 8.5 Other functions

* `split(s, d[, limit])` (`StringClass.java:93-111`): default limit 0 (trailing empty strings dropped,
  as v4); v1–3 return a legacy array. oracle `split('a,b,,', ',')` → `["a", "b"]`.
* `string(x)`: §5.2. `number(x)`, string functions, math functions: identical results in v1–4; only the
  printed form of reals differs in v1 (oracle `[cos(0), sin(0)]` → v1 `[1, 0]`, v2+ `[1.0, 0.0]`;
  `abs(null)` → v1 `0`, v2–4 `0.0`).
* `clone(v[, d])`: v1 deep for legacy arrays (§4); v2–3 as v4 with legacy arrays copied by `d` levels.
* `setToArray`, `intervalToArray`: legacy results (`_v1_3` variants). conf: `intervalToArray([1..2])`
  → 12 ops (1–3); v1 `intervalToArray([1.0 .. 2.0], 0.8)` → `[1, 1,8]`.
* `jsonEncode`/`jsonDecode`: §3.9.
* `typeOf`, `getOperations`, `getUsedRAM`: identical.

---

## 9. Summary table

| Topic | v1 | v2 | v3 | v4 (reference) |
|---|---|---|---|---|
| keywords | case-insensitive, v1 set | case-insensitive, + class words | case-sensitive, + reserved v3 words | = v3 |
| `/*/` comment | yes | no | no | no |
| `.` / member access / objects / classes | no | yes | yes | yes |
| `\"`, `\\` escapes | no (backslash kept) | yes | yes | yes |
| `switch` | no | no | yes | yes |
| built-in class names in code | none | `Class` | all but `Map` | all |
| slices, `?:`, annotations | no | no | no | yes |
| `[]`, `[:]`, `[k: v]` | legacy array | legacy | legacy | `Array` / `Map` |
| missing key read / write | null / create | same | same | `ARRAY_OUT_OF_BOUND` |
| `in` on arrays | value search (strict) | same | same | array: value; map: key |
| storage | cells, copy on store (§4) | references | references | references |
| `@` | reference / no-copy marker | deprecated no-op (named `@p` copies) | same | same |
| `==` / `!=` | loose `eq` | loose | loose | strict |
| `===` warning | no | no | no | `TRIPLE_EQUALS_DEPRECATED` |
| `/` by zero | log + null | IEEE | IEEE | IEEE |
| dynamic `%` by zero | log + null | fatal | fatal | fatal |
| `^=` | power | xor | xor | xor |
| real printing | `DecimalFormat` fr_FR (`1 234,5`, 3 decimals) | `Double.toString` | same | same |
| `string(x)` on non-strings | internal form | internal | internal | export |
| index non-container | silent null | silent null | log | log |
| foreach on non-iterable | silent | log | log | log |
| system-call arity | warning, runs | warning, runs | error | error |
| `f = …` on a function name | allowed | allowed | allowed | error |
| duplicate method / map key | — / W | W / W | W / W | E / E |
| call elimination | no | yes | yes | yes |
| v1 cell charges (§7.1) | yes | no | no | no |
| legacy sort type order | v1 order (null after arrays) | v4 order | v4 order | — |
| v1–3-only functions | `randFloat color subArray removeKey assocReverse assocSort keySort` | same | same | removed |
| v4-only functions | `FUNCTION_NOT_AVAILABLE` | same | same | available |

---

## 10. Open points

1. v1 real formatting: exact tie handling of the JDK `DecimalFormat`/`FloatingDecimal` pair (§5.1.4)
   and the production server locale (§5.1.6).
2. v1 `x = e` on a non-captured local **shares** a container even when `e` is a variable, while `var x = e`
   and global assignment copy (§4.2). Observed consistently in the oracle (and relied upon by no
   conformance case); it may be a regression of the reference's newer backend relative to the historic
   LeekScript 1. Implement as observed.
3. v1 string-literal indexing returns null (§3.2) — only literal and variable cases were checked.
4. v2–3 `Map`-typed declarations creating v4 maps (§6.2).
5. `arrayToSet` in v1–3 fails with an internal compile error (§8.1): implemented as the compilation
   error `COMPILE_JAVA`. `function f() => string { return 5 }` in v1 likewise (§4.4) — the oracle
   fails for a named function returning a value whose type Java cannot cast to the declared one
   (`string` ← integer, `integer` ← string, real or null, `boolean` ← integer, `Array` ← integer, but
   not `string` ← null nor `real` ← integer); **not implemented** (no conformance case; we warn
   `INCOMPATIBLE_TYPE` and convert at run time as v2 does).
6. `stringToNumberConversions` loose cases are only pinned for v1–2 by the conformance suite; the oracle
   gives the same results in v3 (§5.3).
7. Captured-variable aliasing in v1 (`x = @e` making two variables share one cell, §4.2) was verified for
   numbers through one closure only; deeper chains (alias of an alias, aliasing a foreach variable) are
   untested. **Known gap:** aliasing a captured variable to an array *element* (`y = @t[0]` with `y`
   captured: the closure then sees `t[0]`, and writes to `y` go to `t[0]`, `TestReference.java:37`)
   is not implemented — legacy array elements are not cells in this implementation; `y` receives a
   copy of the value.

## Corrections found while implementing (oracle-verified)

These points supersede the sections they name; each was checked with the Java oracle while
building the v1–v3 interpreter.

- **§5.1 (v1 number printing):** the "Open" rounding cases (`3.0005`, `10.0005`, `999.9995`) are
  not ties in binary; plain shortest-digit rounding to 3 decimals reproduces them (25,509 values,
  100% agreement). The point is closed.
- **§3.2 (v1 strings):** indexing a string held in a variable also yields null, at no charge. A
  plain write `x[k] = v` on a non-container logs an error in v1 and v2 as well.
- **§4.2 (v1 parameters):** anonymous functions copy an argument only when it is read from a
  variable or an element; a missing parameter costs C(1); an `@` parameter bound to a variable
  is free.
- **§3.5 (v1 `+`):** the non-array operand is copied. `+=` extends legacy arrays in place on any
  target; sets use `+`.
- **§5.9.4 (v2–v3 classes):** among methods of equal arity, the last declaration wins. `[]` on an
  instance reads only fields and methods; only `keys()` exists.
- **§8 (charges):** three-argument `search` has no dynamic charge; `pop` charges even on an empty
  array; `removeKey` adds a lookup; `arraySort` with a comparator charges the sort once; in v1,
  `arrayFlatten` copies each pushed value.
- **§4.6:** in v1, a typed variable without an initialiser holds null whatever its type.
