# LeekScript standard library — behavioural specification

Status: clean-room description of the official Java implementation, written for the Rust
runtime. It describes *behaviour* in prose; no code from the reference is reproduced.
Scope: the language-level ("non-fight") library — Value, Number/Math, String, Array (v4 and
legacy v1–3), Map, Set, Interval, JSON, Color, System, test asserts (v5), built-in classes and
constants. Fight functions (provided by the fight generator) are only listed in Appendix B.

Operation costs are deliberately **not** specified here: the fixed cost of each function is the
`operations` field of the official function list (`get-all.json`, `data.functions[*].operations`,
mirrored by the integer third argument of the registrations in `LeekFunctions.java`), and the
dynamic, size-dependent charges are covered by the operations-counting document. Where this
document says "logs an error", the logging itself also has a cost (see that document).

## 0. Conventions

### 0.1 Sources

All `File.java:line` citations are relative to
`upstream/leekscript/src/main/java/leekscript/` (sub-folders omitted when unambiguous):
`runner/LeekFunctions.java` (registry), `runner/classes/{Number,String,Value,System,JSON,Color,Test,Standard}Class.java`,
`runner/values/{Array,LegacyArray,Map,Set,IntegerInterval,RealInterval,BigInteger,Object,Class}LeekValue.java`,
`runner/AI.java`, `runner/LeekOperations.java`, `runner/LeekValueComparator.java`,
`runner/LeekValueManager.java`, `compiler/JavaWriter.java`, `compiler/expression/LeekFunctionCall.java`,
`util/Json.java`. `gen:` prefixes refer to `upstream/leek-wars-generator/src/main/java/com/leekwars/generator/`.
Tests (`test:`) are `upstream/leekscript/src/test/java/test/*.java`.

### 0.2 Versions

* Language versions 1–4 are public; **v4 is the default**. v5 exists in the reference but is
  gated (allow-list); everything marked "v5" is unreleased behaviour.
* v1–3 use the *legacy array* (ordered hash with integer and string keys); v4+ splits it into
  **array** (dense list) and **map** (insertion-ordered dictionary). Many functions therefore
  have two implementations; §5 describes the v4 array, §6 the legacy array.
* Registry fields that gate versions (`LeekFunctions.java:771-797`): `minVersion` (calling below
  it is the compile error `FUNCTION_NOT_AVAILABLE`), `maxVersion` + optional `replacement`
  (calling above it is `REMOVED_FUNCTION` or `REMOVED_FUNCTION_REPLACEMENT`, which names the
  replacement, following replacement chains to a name valid in the target version,
  `LeekFunctions.java:904-918`, `LeekFunctionCall.java:1715-1738`).

### 0.3 Value vocabulary

| LeekScript | Representation to reproduce |
|---|---|
| `null` | null |
| boolean | true/false |
| integer | signed 64-bit, wrapping arithmetic |
| real | IEEE-754 binary64 |
| big_integer (v4+) | arbitrary precision, capped at 2^20 bits (`BigIntegerValue.java:43`) |
| string | sequence of **UTF-16 code units**; every index/length in this document is in code units |
| array (v4+) | dense list, identity-hashed |
| legacy array (v1–3) | ordered hash, keys = integer or string (or object), values boxed |
| map (v4+) | insertion-ordered hash map |
| set | insertion-ordered hash set |
| interval | integer interval (64-bit bounds, `Long.MIN_VALUE`/`MAX_VALUE` mean −∞/+∞) or real interval (±Infinity bounds), each end open/closed |
| object | `Object` instance (ordered fields) or user-class instance |
| class, function | first-class values |

"Type id" below means the value returned by `typeOf` (§2.3).

## 1. Common rules (apply to every function unless stated otherwise)

### 1.1 Name resolution

* A user function, global, local, parameter or method with the same name **shadows** the system
  function in every version (`test:TestSystem.java:54-63`, `test:TestNumber.java:1643-1645`).
* In v3+, a call with an argument count outside `[min arity, max arity]` of the function is the
  compile error `INVALID_PARAMETER_COUNT` (`LeekFunctionCall.java:1741-1745`).
  **Open:** v1–v2 do not run this check; what the generated call does with a wrong count was not
  determined (no test covers it).
* Optional arguments are expressed as separate overloads ("versions"); there are no default
  values inside the implementation except where documented.

### 1.2 Overload selection

A function owns an ordered list of versions `(return type, parameter types)`.
* At compile time, each version is scored against the static argument types
  (`LeekFunctionCall.java:1801-1870`): equal type 0, upcast 1, safe downcast 100, unsafe
  downcast 1000, incompatible 10000 (capped at 1000 per version); the lowest score wins, ties
  are kept together. A statically incompatible argument produces `WRONG_ARGUMENT_TYPE`
  (warning; **error in strict mode**). When all arguments are statically exact, the
  implementation is called directly.
* Otherwise the call goes through a *generic wrapper* (`JavaWriter.java:986-1030`) built from
  the retained versions: every version except the first is tried in order by **runtime type
  test of all its arguments** (integer → is it a 64-bit integer, big_integer → is it a big
  integer, …); if none matches, the **first** version is the fallback and each of its
  arguments is *converted* (§1.3). Example: `abs(x)` with `x` of unknown type uses the integer
  implementation when `x` is an integer, the big_integer one when `x` is a big integer, and
  otherwise converts `x` to real (so `abs("-5")` is `5.0`, `abs(null)` is `0.0` in v2–4,
  `test:TestNumber.java:1029-1031`).

### 1.3 Argument conversion (fallback path)

`JavaWriter.java:1107-1160`. Per declared parameter type:

| Declared | Conversion of the actual value |
|---|---|
| any | passed unchanged |
| integer | *to-integer*: integer → itself; real → truncation toward zero with saturation (NaN → 0, ±∞ → ±2^63 bounds); big_integer → low 64 bits (two's complement wrap); boolean → 1/0; array/map/set/object/legacy array → its size; integer interval → `intervalSize`; real interval → `intervalSize` truncated; string → `"true"`→1, `"false"`→0, `""`→0, a string accepted by `Long.parseLong` (optional sign, decimal digits incl. any Unicode decimal digit, in range) → that value, **any other string → its length**; function → 0; null → 0 (v5: see §1.5). Classes and other values are a host error ("invalid value", fatal). (`AI.java:1456-1492`) |
| real | *to-real*: same table with: integer → exact conversion; big_integer → nearest double; strings accepted by `Double.parseDouble` (leading/trailing chars ≤ U+0020 ignored, sign, `NaN`, `Infinity`, decimal with optional exponent, hex float with `p` exponent, optional `f/F/d/D` suffix; `NumberSyntax.java`) → parsed value, other strings → length; null → 0.0. (`AI.java:1494-1530`) |
| string | *to-string* (`AI.string`, §1.10): never fails, `null` becomes `"null"`, numbers are formatted, containers rendered. |
| big_integer | integer, real (truncated toward zero, exact for large finite reals, saturating for ±∞/NaN), boolean (1/0), string (parsed) → big integer (`BigIntegerValue.java:231-245`). |
| array (v4+) | must be an array; otherwise logs `WRONG_ARGUMENT_TYPE` (argument number, value, its type, `"Array (V4+)"`) and the call **returns the default value** (§1.4) (`AI.java:4289-4295`). Library arguments are numbered **from 1** (`count('x')` → `["1", "x", "string", "Array (V4+)"]`; a method receiver is argument 1), user-function parameters from 0 (oracle). |
| array (v1–3) | must be a legacy array; otherwise logs `WRONG_ARGUMENT_TYPE` (expected `"Array (V1-3)"`) and **substitutes a fresh empty legacy array**, then runs the function on it (`AI.java:4336-4342`). |
| map | must be a map; otherwise logs `WRONG_ARGUMENT_TYPE` (expected `"Map"`) and returns the default. |
| function | must be a function value (user function, lambda, system function, bound method); otherwise logs `WRONG_ARGUMENT_TYPE` (expected `"Function"`) and returns the default. |
| set, interval, any other class-typed parameter | must be of that kind **or null**; otherwise the call silently returns the default (no log) (`AI.java:2100-2104`). A `null` passes through and the implementation is then invoked on nothing — a host null-dereference that ends the AI turn (**Open:** exact error surfaced; the generator maps such host exceptions via `throwableToError`). |
| boolean | must be a boolean, else default. **Open:** a `null` reaches an unboxing failure (host exception). Only `setBit`'s third argument uses it. |
| integer-or-null | integer kept, null kept, real/big truncated, anything else → default (`AI.java:2088-2093`). |

### 1.4 Default return values (wrong argument type)

When a conversion above fails, the call evaluates to the default of the **fallback version's
return type** (`JavaWriter.java:1015-1020`, `common/*Type.java getDefaultValue`): void/any → `null`;
boolean → `false`; integer → `0`; real → `0.0`; string → `""`; array → a new empty array (legacy
array in v1–3); map → new empty map; set → new empty set; integer interval → new empty integer
interval; real interval → new empty real interval; big_integer → `0`.
Examples (`test:TestSystemFunctionArguments.java:37-59`): `setContains('x', 1)` → `false`,
`setSize('x')` → `0`, `intervalMin('x')` → `0.0`, `intervalToArray('x')` → `[]`,
`push('x', 1)` → `null`.

### 1.5 v5: null to a numeric parameter

In v5 (`NULL_ARGUMENT_NOT_ZERO`), a `null` passed to an integer or real parameter is no longer
0: it logs `WRONG_ARGUMENT_TYPE` (argument number from 1, `null`, `null`, `integer`/`real`) and
the call returns its default; in a strict file it is a
fatal `WRONG_ARGUMENT_TYPE` error (`AI.java:2051-2071`). Example: `'hello'.substring(null, 2)`
→ `""` (`test:TestV5Types.java:230`).

### 1.6 System functions as values

A system function used as a value (`var f = cos`) becomes a function value named
`"#Function <name>"` (`JavaWriter.java:1064-1085`). Calling it:
* charges the function's fixed cost;
* picks a wrapper by the number of supplied arguments among groups of same-arity versions;
  if fewer arguments than the first group's arity are supplied the result is `null`; extra
  arguments are ignored;
* all arguments go through the §1.3 conversions. Versions of the same arity that differ only
  by interval bound type are merged, with the **last** declared version as fallback
  (`CallableVersion.java:82-91`). Consequence: through a value, `intervalMin('x')` is `0`
  (integer default) and `intervalToArray([1..5], 2)` yields reals `[1.0, 3.0, 5.0]`
  (`test:TestInterval.java:66-71`).
* `getSourceLine`/`getSourceFile` behave differently as values (§11).

### 1.7 Callbacks

Callbacks are called with a fixed positional argument list (documented per function). A
user function/lambda that declares fewer parameters ignores the extra ones; declared but
missing parameters receive their default (`null` for untyped) (`AnonymousFunctionBlock.java:132`,
`FunctionBlock.java:869`). A callback's result used as a condition is tested with the
language truthiness rule (`AI.java:1329`: false, 0, 0.0, null, `""`, `"0"`, `"false"`, empty
array/map/set/object/legacy array, empty interval are falsy; functions and classes truthy).
Errors raised inside a callback propagate out of the library function unchanged.
In v1–3 (legacy arrays) the callback arity is inspected instead (§6.3).

### 1.8 Equality flavours used by the library

| Name | Definition | Used by |
|---|---|---|
| **loose** | the `==` operator (`AI.java:1125-1246`, see operators spec) | legacy `inArray`, legacy `search`(3 args), legacy `removeElement` (same type id required) |
| **strict** | the `===` operator (`AI.java:1252-1273`): null only equals null; otherwise same type id (all numbers share one id) and loose equality; plain objects and class instances by identity. Arrays/maps/sets compare structurally (elements by loose equality, map values per key, set membership by *native* equality). | `search` (2 args), `inArray`, `mapSearch` (v4) |
| **native** | the host collections' own equality: integers equal integers of same value, reals equal reals of same value (`NaN` equals `NaN`, `0.0` ≠ `-0.0` — Java `Double.equals`), big integers by value, strings by content, booleans by value, `null` only null; **an integer never equals a real** (`1` ≠ `1.0`), big integer ≠ integer; arrays, maps, sets, intervals, objects, functions by **identity**. Hashing is consistent with it. | map keys, set elements, `removeElement` (v4), `search`(3 args, v4), `arrayRemoveAll`, `arrayUnique`, `arrayFrequencies`, `arrayToSet`, `mapContains`, `mapContainsKey`, `mapRemoveAll`, all set operations |

**Open:** the exact `Double.equals`/hash semantics for `NaN` and `-0.0` as map keys/set
elements follow Java boxing rules (bit-pattern based after NaN canonicalisation); reproduce
"same bits after canonical NaN" to be safe.

### 1.9 Orderings

**Sort order** (`sort`, `arraySort` without comparator; `ArrayLeekValue.java:36-91`): compare
type ids first — null(0) < number(1) < boolean(2) < string(3) < array(4) < function(5) <
class(6) < object(7) < map(8) < set(9) < interval(10). Within a type: booleans false < true;
two integers exactly; if either is a big integer and both are integer-like, exactly; otherwise
both converted to double and compared with Java `Double.compare` (−0.0 < 0.0, NaN greater than
everything incl. +∞, NaN equal to NaN); strings by UTF-16 code-unit lexicographic order;
arrays by size only; all other same-type pairs compare **equal**. Sorting is **stable**.

v1 legacy sort uses another type order (`LegacyArrayLeekValue.java:129-148`,
`LeekValueType.java:7-16`): number(1) < boolean(2) < array(3) < null(4) < string(5) <
function(6) < class(7) < object(8) < set(9) < interval(10); v2–3 legacy sort uses the v4 order
(arrays compared by size).

**Min/max order** (`arrayMin/Max`, `mapMin/Max`, `setMin/Max`; `LeekValueComparator.java:15-55`),
a *non-symmetric* relation `cmp(a, b)`:
* a null: 0 if b null else −1;
* a boolean: b null → +1; b boolean → false < true; otherwise −1;
* a number: b number → numeric as above; b boolean or null → +1; otherwise −1;
* a string: b string → code-unit order; b number/boolean/null → +1; otherwise −1;
* a legacy array: b legacy array → by size; b null → −1 (sic); otherwise +1;
* anything else (v4 array, map, set, object, function, interval, class): **always −1**.
Min keeps the first element and replaces it whenever `cmp(candidate, current) < 0`; max when
`> 0`. Hence null < boolean < number < string for scalars, and among "anything else" values
`min` returns the **last** such element encountered while `max` keeps the earlier one (e.g.
`mapMin` of `[1:null, 2:15]` is `null`, `test:TestMap.java:544`).

The sort algorithm is Java's **TimSort** (`List.sort`/`Collections.sort`): binary insertion
sort for fewer than 32 elements, natural-run detection (strictly descending runs reversed),
merge with galloping (`MIN_GALLOP` 7, adaptive). A user comparator therefore sees exactly the
comparison sequence of Java's TimSort, which matters for side effects and op counting; an
inconsistent comparator can raise "Comparison method violates its general contract!", which
the generator turns into an `AI_INTERRUPTED` error that ends the turn
(`gen:fight/entity/EntityAI.java:589-598`). The Rust port must reimplement TimSort bit-for-bit
(including the contract-violation detection points).

### 1.10 String conversion (`string`, `debug`, `join`, string parameters)

Two renderings exist (`AI.java:2113-2245`); full formatting belongs to the value-model spec,
summary here:
* *string* rendering (`AI.string`): a top-level string is returned as is; booleans
  `true`/`false`; `null` → `"null"`; integers in decimal; reals: v2+ Java `Double.toString`
  (shortest round-trip digits, Java 25 algorithm: plain notation with at least one fractional
  digit for 10^-3 ≤ |x| < 10^7, otherwise `d.dddE±n`), `∞`/`-∞` for infinities, `NaN`;
  v1: Java `DecimalFormat` with the JVM default locale (tests run with a French locale, giving
  `54,123`; **Open:** grouping separators and the production locale);
* *export* rendering (`AI.export`): like *string* but strings are wrapped in double quotes
  (no escaping).
* Containers render their elements with *export* in both modes: arrays `[a, b]`, maps
  `[k : v]` (empty map `[:]`), sets `<a, b>`, legacy arrays `[a, b]` when keys are exactly
  0..n−1 in order else `[k : v, …]`, objects `{a: 1}` / `ClassName {x: 1}` (in *string* mode
  an object's field values use *string* rendering), user `string()` method if present,
  classes `<class Name>`, functions their name (`#Function cos`, `#Anonymous Function`, …),
  integer intervals `[1..5]`, `]-∞..5]`, real intervals `[1.0..2.0]` or `[..]` when empty,
  big integers in full up to ~66 bits else `first10digits...last10digits`.
* Every non-scalar container already rendered once in the current rendering prints `<...>`
  on any later occurrence — the "visited" set is never popped, so *shared* (not only cyclic)
  references collapse (`test:TestArray.java:842`).
* Building a string longer than 2^25 code units is the fatal error `OUT_OF_MEMORY`
  (`AI.java:100,688`, `test:TestJSON.java:174-176`).

### 1.11 Randomness

All library randomness comes from the AI's generator (`AI.java:347-372`), a
`java.util.Random` instance:
* `seed(s)`: state = (s XOR 0x5DEECE66D) mod 2^48.
* `next(bits)`: state = (state × 0x5DEECE66D + 0xB) mod 2^48; result = top `bits` bits
  (`state >>> (48 − bits)`) as a signed 32-bit int.
* `nextInt(bound)`: r = next(31); if bound is a power of two → (bound × r) >> 31; else repeat
  {u = r; r = u mod bound} while u − r + (bound − 1) overflows to negative (32-bit), drawing a
  new u = next(31) each retry.
* `nextDouble()`: ((next(26) << 27) + next(27)) × 2^−53, in [0, 1).
* `getInt(min, max)` (inclusive, 32-bit): if `max − min + 1 ≤ 0` (32-bit arithmetic) → 0
  without consuming randomness; else `min + nextInt(max − min + 1)`.
* `getDouble()` = `nextDouble()`.
Seeding: outside a fight the generator is unseeded (OS entropy). In a fight, each entity's AI is
seeded with `mix64(fightSeed × 0x9E3779B97F4A7C15 + fid)` where mix64 is the SplitMix64
finaliser (`z ^= z>>>30; z *= 0xBF58476D1CE4E5B9; z ^= z>>>27; z *= 0x94D049BB133111EB;
z ^= z>>>31`, all wrapping 64-bit) (`gen:fight/Fight.java:172-174,204`, `gen:util/Util.java:25-29`).
Shuffling (`shuffle`, `sort(a, 2)`, `arrayRandom`) draws **one** `getInt(0, 2^31−2)` from the AI
generator, seeds a *new* `java.util.Random` with it, and runs Java's `Collections.shuffle`:
for i from n down to 2, swap elements `i−1` and `nextInt(i)` (`ArrayLeekValue.java:608-617`).

### 1.12 Errors

* *Logged* errors (`addSystemLog`) do not stop the program: the function continues/returns as
  documented. They are visible in the AI console with an error code.
* *Fatal* errors (`LeekRunException`: `OUT_OF_MEMORY`, `TOO_MUCH_OPERATIONS`,
  `INTERVAL_INFINITE_CLOSED`, strict-mode errors…) end the current AI execution.
* Host exceptions (stack overflow, concurrent modification, sort contract violation,
  arithmetic) end the turn; the generator maps them (`gen:fight/entity/EntityAI.java:543-610`):
  modifying a map/set structurally from inside its own iteration callback →
  `MODIFICATION_DURING_ITERATION`.

### 1.13 v5 object-oriented forms

In v5 (`LeekFunctions.java:437-465`, `docs/v5.md` §2):
* Array, Map, Set and String functions lose their free form (`REMOVED_FUNCTION_REPLACEMENT`
  pointing to the method form) but remain callable as **methods** `value.name(args)` (receiver
  = first parameter) and through the **namespace** `Array.name(a, …)`, `Map.…`, `Set.…`,
  `String.…`. Method names are the registry name or the `alias` listed per function below.
* Number functions registered before v4 (all math, `rand*`, `toFixed`) lose their free form
  and become `Math.name(…)` / `Number.name(…)` / `x.name()`; v4 bit utilities stay free.
* Value, JSON (`JSON.encode/decode`), System, Color and Interval keep free forms; Interval
  also gets method aliases. `fromCodePoint` becomes `String.fromCodePoint(c)`.
* Aliases are method/namespace-only names with `minVersion` 5 (`LeekFunctions.java:860-875`).
* A method call on a receiver of statically unknown type is resolved at run time (v5).

## 2. Value functions (`standardClass` "Value")

Registered at `LeekFunctions.java:23-30`, implemented in `classes/ValueClass.java`. All are
free functions in every version (v5 also `Value.name(…)`).

### 2.1 `string(value) → string`
* Any argument. A string is returned unchanged. Otherwise v1–3 return the *string* rendering
  and v4+ the *export* rendering (§1.10) (`ValueClass.java:15-23`).
  Hence in v4 `string(['a'])` is `["a"]`, `string({a: 'x'})` is `{a: "x"}`, `string(1.0)` is
  `1.0`, `string(null)` is `null`.
* Never fails; very long results raise `OUT_OF_MEMORY` (§1.10).

### 2.2 `number(value) → integer | real`
`ValueClass.java:25-39`.
* A number (integer, real, big integer) is returned unchanged.
* A string: if it contains a `.` and is accepted by Java `Double.parseDouble` (§1.3 real
  syntax: surrounding blanks, exponent, `NaN`, `Infinity`, hex float, `f/d` suffix allowed) →
  that real; if it contains no `.` and is accepted by `Long.parseLong` (optional `+`/`-`, decimal
  digits, any Unicode decimal digit, no blanks, in 64-bit range) → that integer.
* **Everything else is integer `0`**: unparsable strings (`'abc'`, `'12abc'`, `'1e3'` (no dot),
  `' 12'`, `'0x10'`, `'-'`, `'1.2.3'`, out-of-range `'99999999999999999999'`), booleans
  (`number(true)` is 0), null, containers, functions (`test:TestNumberSyntax.java:66-75`).
  This differs from the implicit numeric coercion of §1.3.

### 2.3 `typeOf(value) → integer`
Returns the type id (`ValueClass.java:41-43`, `LeekValueManager.java:143-157`):
`TYPE_NULL` 0, `TYPE_NUMBER` 1 (integer, real **and big integer**), `TYPE_BOOLEAN` 2,
`TYPE_STRING` 3, `TYPE_ARRAY` 4 (array and legacy array), `TYPE_FUNCTION` 5, `TYPE_CLASS` 6,
`TYPE_OBJECT` 7 (plain objects and class instances), `TYPE_MAP` 8, `TYPE_SET` 9,
`TYPE_INTERVAL` 10. Same numbering in every version.

### 2.4 `clone(value[, depth]) → any`
`ValueClass.java:45-51`, `LeekOperations.java:44-100`.
* `depth` defaults to **1** and is converted to a 32-bit int (truncation of the 64-bit value).
* null, numbers, big integers, booleans, strings, intervals, functions and classes are returned
  as is (immutable or shared).
* depth 0 returns the same container (no copy).
* depth d ≥ 1 on an array, map, set, plain object, legacy array or class instance returns a new
  container of the same kind whose elements/values are `clone(element, d − 1)` — so depth 1
  is a shallow copy (elements shared), depth 2 also copies the first level of nested
  containers, etc. Map **values** are cloned at d − 1 but map **keys are shared** (never cloned)
  (`MapLeekValue.java:77-89`); set elements are cloned at d − 1; object fields keep their
  visibility/final flags (`ObjectLeekValue.java:48-60`); class instances use their generated
  copy constructor (fields cloned at d − 1). Insertion order is preserved.
* A negative depth never reaches 0 and copies the whole graph; there is no cycle detection
  (a cyclic structure overflows the stack).
* v1 legacy arrays: every copied element is itself cloned at depth 1 regardless of `depth`,
  which amounts to a deep copy (`LegacyArrayLeekValue.java:350-370`).
* Clone allocates RAM for the copies (may raise `OUT_OF_MEMORY`).

### 2.5 `unknown(value) → any`
Returns its argument unchanged but statically typed `any` (a testing helper that defeats static
typing). Not in the official list. (`ValueClass.java:11-13`)

## 3. Number / Math functions (`standardClass` "Number")

Registered at `LeekFunctions.java:37-140`, implemented in `classes/NumberClass.java`.
Versions: everything below exists in v1–v4 except the functions marked **v4+**
(`setMinVersion(4)`). In v5 the pre-v4 functions (math, `rand*`, `toFixed`) are only
available as `Math.f(…)`/`Number.f(…)`/`x.f()`; the v4+ bit utilities stay free.

**Precision.** Real functions delegate to `java.lang.Math`, which may differ from `StrictMath`
(fdlibm) by one ulp; the results are those of the JVM that runs the reference. Measured on
HotSpot x86_64 (OpenJDK 27.0.1, AMD Zen 5) with millions of random arguments per function over
several ranges (tiny, `[-1, 1]`, `[-10³, 10³]`, near multiples of π/2, near 1, overflow and
underflow thresholds, huge, subnormal, specials):

* `asin acos atan atan2 hypot sqrt`: `Math` = `StrictMath` on every argument (fdlibm 5.3;
  `sqrt` correctly rounded). The implementation (`leekscript_runtime::jmath`) is bit-exact:
  fdlibm algorithms, `atan2` ported from fdlibm 5.3 (the `libm` crate's `atan2` differs from it
  when `|y/x|` > 2^60 and `x` < 0).
* `sin cos tan exp log log10 pow cbrt`: HotSpot replaces them, in the interpreter and in C1/C2
  code alike (identical results under `-Xint`, before and after warm-up), by hand-written
  x86_64 stubs derived from Intel's LIBM; `-XX:-UseLibmIntrinsic` gives yet other results. These
  are table-driven algorithms specific to the JVM build and the CPU (`log`, `log10` and `pow`
  round the result of the approximate-reciprocal instruction `rcpps`, whose exact value differs
  between CPU models), and aarch64 JVMs use fdlibm instead. **Known gap:** the implementation
  uses the `libm` crate (musl/fdlibm, identical on every target), which differs from the
  x86_64 stubs in the last bit on about `sin` 2.5 %, `cos` 2.6 %, `tan` 2.5 %, `exp` 4.5 %,
  `log` 2.5 %, `log10` 0.5 %, `cbrt` 0.2 %, `pow` 7.9 % of arguments (always ≤ 1 ulp). A
  bit-exact port of the stubs is possible (verified: 0 mismatches on this CPU) but the stubs'
  code and tables are GPLv2-licensed OpenJDK sources, so it is not part of this toolchain.
* `log2(x)` = `Math.log(x) / Math.log(2)`, and the sort cost `5 · n · ln n` uses the same `log`.

### 3.1 `abs(x)`
Versions: `(real) → real`, `(integer) → integer`, `(big_integer) → big_integer`
(`LeekFunctions.java:37-41`, `NumberClass.java:12-22`).
* integer: two's complement absolute value — `abs(-2^63)` stays `-2^63`.
* real: sign bit cleared (`abs(-0.0)` = `0.0`, NaN stays NaN).
* big integer: exact.
* Other values: converted to real (§1.2): `abs("-5")` = `5.0`, `abs(null)` = `0.0` (v2–4),
  strict mode `abs(null)` is a compile error.

### 3.2 `min(a, b)`, `max(a, b)`
Versions `(real, real) → real`, `(integer, integer) → integer`, `(big, big) → big`
(`LeekFunctions.java:42-51`, `NumberClass.java:24-46`).
* Two integers / two big integers: exact.
* Any other combination: both converted to real, Java `Math.min/max`: if either is NaN the
  result is NaN; `min(-0.0, 0.0)` = `-0.0`, `max(-0.0, 0.0)` = `0.0`. Mixed integer/real gives a
  real (`min(1, 2.5)` = `1.0`).
* Array/map/set `min`/`max` are different functions (`arrayMin`, …).

### 3.3 Trigonometry: `cos(a)`, `sin(a)`, `tan(a)`, `acos(x)`, `asin(x)`, `atan(x)`, `atan2(y, x)`
`(real…) → real` (`LeekFunctions.java:52-58`, `NumberClass.java:48-74`). Java `Math` semantics
(radians; `acos`/`asin` outside [−1, 1] → NaN; `atan2` argument order y then x, full IEEE
special cases).

### 3.4 `toRadians(deg)`, `toDegrees(rad)`
`(real) → real`. `deg × 0.017453292519943295` and `rad × 57.29577951308232` (single
multiplication by the double constant, as Java 9+ `Math.toRadians/toDegrees`)
(`NumberClass.java:76-82`).

### 3.5 `floor(x)`, `ceil(x)`, `round(x)`
Versions `(real) → integer`, `(integer) → integer` (`LeekFunctions.java:61-72`,
`NumberClass.java:84-106`).
* integer argument: returned unchanged.
* real argument: `floor`/`ceil` = `Math.floor/ceil` then conversion to 64-bit integer with
  saturation (NaN → 0, ±∞ / out of range → `±2^63` bounds). `round` = Java `Math.round(double)`:
  the integer nearest to x, ties toward +∞ (`round(2.5)` = 3, `round(-2.5)` = −2,
  `round(0.49999999999999994)` = 0), NaN → 0, saturating.
* big integers fall to the real path (converted to double first).

### 3.6 `sqrt(x)`, `cbrt(x)`, `exp(x)`, `log(x)`, `log10(x)`, `log2(x)`
`(real) → real` (`LeekFunctions.java:73-78`, `NumberClass.java:108-136`).
* `log` is the natural logarithm; `log(0)` = −∞, negative → NaN.
* `log2(x)` is computed as `Math.log(x) / Math.log(2)` (not an exact base-2 log; results may
  be off by an ulp, e.g. not exactly an integer for exact powers of two in some cases).

### 3.7 `pow(base, exp)`
Versions `(real, real) → real`, `(big, big) → big` (`LeekFunctions.java:79-82`,
`NumberClass.java:138-146`).
* Unless both arguments are integers with at least one big integer, both are converted to real
  and Java `Math.pow` is used: `pow(2, 10)` is the real `1024.0`, `pow(2L, 2.5)`, `pow(2L, "3")`
  and `pow(2L, null)` are reals. With two integers, one big (`pow(2L, 10)`), the other is first
  converted to a big integer (a creation, `C(4 + ⌊bits/1000⌋)`) and the result is the big
  integer power below (oracle).
* Two big integers: exponent negative → `0` (even for base 1); exponent clamped to 2^31−1;
  exponent 0, and bases whose two's-complement bit length is ≤ 1 (−2, −1, 0, 1) are computed
  directly without size check; otherwise
  if `exponent × bitLength(base)` > 2^20 the result is refused with the fatal `OUT_OF_MEMORY`
  (plus a warning log line) (`BigIntegerValue.java:110-127,388-393`).

### 3.8 `hypot(x, y)`
`(real, real) → real`, Java `Math.hypot` (no intermediate overflow; ±∞ if either is infinite
even if the other is NaN).

### 3.9 `signum(x)`
Versions `(real) → integer`, `(integer) → integer`, `(big) → integer`
(`NumberClass.java:174-184`): −1, 0 or 1. Real: `signum(-0.0)` = 0, `signum(NaN)` = 0.

### 3.10 Random numbers: `rand()`, `randInt(a, b)`, `randReal(a, b)`, `randFloat(a, b)`
(`LeekFunctions.java:83-86`, `NumberClass.java:148-168`; generator: §1.11)
* `rand() → real`: one `nextDouble()`, in [0, 1).
* `randInt(a, b) → integer`: uniform in **[min(a, b), max(a, b))**: `getInt` when both ends fit in
  32 bits, else `getLong` (`min + trunc(nextDouble() × span)`) in v5; up to v4 the bounds are cut
  to 32 bits first (LeekScript `bcc97d9`). Quirks: `randInt(5, 5)` returns **0** (empty range, no draw); ranges
  whose span overflows also return 0.
* `randReal(a, b) → real`: if a > b the bounds are swapped; result `lo + nextDouble() × (hi − lo)`,
  in [lo, hi). Available v1+ (current name).
* `randFloat` — v1–3 only (`maxVersion 3`, replacement `randReal`); identical to `randReal`.
  Official list marks it deprecated.

### 3.11 Bit utilities on integers — **v4+**
(`LeekFunctions.java:93-121`, `NumberClass.java:186-263`). 64-bit two's complement throughout.
* `bitCount(x) → integer`: number of 1 bits (`bitCount(-1)` = 64). Big integer: number of bits
  that **differ from the sign bit** (Java `BigInteger.bitCount`; for negatives this counts the
  zero bits).
* `trailingZeros(x)`: count of trailing zero bits, 64 for 0. Big integer: index of the lowest
  set bit, **−1 for 0**.
* `bitLength(x)`: integer → 64 − leadingZeros(x), so 0 for 0 and **64 for any negative**; big
  integer → minimal two's-complement length excluding the sign bit (0 for 0 and −1).
* `leadingZeros(x)`: count of leading zero bits (64 for 0).
* `setBit(x, bit[, value])` → same kind as x. `value` defaults to true; an integer `value` means
  "≠ 0", a boolean is used as is. Integer x: the bit index is taken **modulo 64** (Java shift
  semantics: `setBit(0, 64)` sets bit 0, negative indices wrap). Big integer x: negative index →
  x unchanged; if the bit already has the requested value x is returned unchanged; otherwise
  the result size is checked against 2^20 bits (fatal `OUT_OF_MEMORY`). **Open:** which overload
  a dynamically-typed third argument selects (integer vs boolean wrapper).
* `testBit(x, bit) → boolean`: integer: bit index modulo 64. Big integer: negative index → false;
  index ≥ bitLength → true iff x is negative (infinite sign extension).
* `bitReverse(x)`: reverse the 64 bits. `byteReverse(x)`: reverse the 8 bytes.
* `rotateLeft(x, n)`, `rotateRight(x, n)`: 64-bit rotation; `n` is reduced to 32 bits then
  taken modulo 64 (negative rotates the other way).
* `binString(x)`, `hexString(x) → string`: integer → **unsigned** representation of the 64-bit
  pattern, no leading zeros, lowercase hex (`hexString(-1)` = 16 `f`; `binString(0)` = `"0"`).
  Big integer → signed representation with a leading `-` for negatives, lowercase.
* `realBits(x) → integer`: raw IEEE-754 bits of the double (NaN payload preserved).
  `bitsToReal(i) → real`: inverse.
* `isFinite(x)`, `isInfinite(x)`, `isNaN(x) → boolean` on a real (arguments converted to real:
  `isNaN("abc")` is false because "abc" converts to 3).
* `isPermutation(x, y) → boolean`: true iff the multisets of **decimal digits** of |x| and |y|
  are equal; the sign is ignored and 0 has no digits (`isPermutation(0, 0)` true,
  `isPermutation(1, 0)` false, works for −2^63) (`NumberClass.java:334-343`).

### 3.12 `toFixed(x, digits) → string`
Versions `(real, int)`, `(int, int)`, `(big, int)` (`LeekFunctions.java:130-134`,
`NumberClass.java:281-312`). Available in all versions (v5: `Math.toFixed`). Exactly two
arguments (v3+: one argument is `INVALID_PARAMETER_COUNT`).
* `digits` is clamped to [0, 100].
* real: NaN → `"NaN"`, +∞ → `"∞"`, −∞ → `"-∞"`. Otherwise start from the **shortest decimal
  representation of the double** (the digits of `Double.toString`), treat it as an exact
  decimal; if it has more than `digits` fractional digits, round it to `digits` places with
  **round-half-up** (away from zero on a tie of the decimal string); then print in plain
  notation (never an exponent) padded with zeros to exactly `digits` fractional digits; no
  decimal point when `digits` = 0. Zero is never signed. Examples
  (`test:TestNumber.java:1595-1640`): `toFixed(1.005, 2)` = `"1.01"`, `toFixed(2.5, 0)` = `"3"`,
  `toFixed(-2.5, 0)` = `"-3"`, `toFixed(-0.004, 2)` = `"0.00"`, `toFixed(1e20, 2)` =
  `"100000000000000000000.00"`, `toFixed(3.14159, -3)` = `"3"`.
* integer / big integer: exact decimal digits followed by `.` and `digits` zeros
  (`toFixed(9007199254740993, 1)` = `"9007199254740993.0"`).

## 4. String functions (`standardClass` "String")

Registered at `LeekFunctions.java:145-172`, implemented in `classes/StringClass.java` (static
functions, receiver = first argument). Free form v1–4; v5: method `s.f(…)` or
`String.f(s, …)`. Non-string string arguments are converted with *to-string* (§1.3), so
`length(12)` is 2 and `length(null)` is 4. Indices and lengths are UTF-16 code units; index
arguments use *to-integer*.

### 4.1 `length(s) → integer`
Number of UTF-16 code units (`StringClass.java:36-39`); an astral character counts 2.

### 4.2 `charAt(s, i) → string | null`
The single code unit at `i` as a one-unit string (can be a lone surrogate); `null` if `i < 0`
or `i ≥ length` (no error) (`StringClass.java:12-16`).

### 4.3 `substring(s, start[, length]) → string | null`
**The third argument is a length, not an end index** (`StringClass.java:41-55`).
* 2 arguments: `null` if `start < 0` or `start ≥ length(s)` (so `substring("abc", 3)` is null,
  not `""`); else the suffix from `start`.
* 3 arguments: `null` if `start < 0`, `start ≥ length(s)`, `len < 0` or `start + len > length(s)`;
  else the `len` units from `start`. Note `substring("", 0, 0)` is null while
  `substring("abc", 0, 0)` is `""`.

### 4.4 `replace(s, search, replacement) → string`
Literal (non-regex) replacement of **all** non-overlapping occurrences scanned left to right
(Java `String.replace(CharSequence, CharSequence)`); `$` and `\` have no special meaning.
Empty `search` inserts `replacement` before every code unit and at the end
(`replace("ab", "", "-")` = `"-a-b-"`) (`StringClass.java:57-63`).

### 4.5 `indexOf(s, needle[, from]) → integer`
First code-unit index of `needle` at or after `from`, or −1 (`StringClass.java:76-86`). `from`
defaults to 0 and is clamped to [0, length] (no 32-bit wrap: `indexOf('bonjour', 'o',
4294967297)` = −1). An empty needle returns the clamped `from`.

### 4.6 `contains(s, needle)`, `startsWith(s, prefix)`, `endsWith(s, suffix)` → boolean
Plain code-unit comparisons; an empty needle/prefix/suffix gives true
(`StringClass.java:88-91,132-140`).

### 4.7 `split(s, delimiter[, limit]) → array of strings`
`StringClass.java:93-120`. The delimiter is literal. Semantics are Java `String.split` with a
quoted pattern and `limit` converted to a 32-bit int:
* `limit > 0`: at most `limit` pieces, the last containing the unsplit remainder.
* `limit = 0`: unlimited, then **trailing empty strings are removed** (so `split(",", ",")` is
  `[]` and `split("a,b,", ",")` is `["a", "b"]`).
* `limit < 0`: unlimited, trailing empties kept.
* Empty delimiter: splits between every code unit (no leading empty piece; the zero-width
  match at the end yields a trailing `""` that survives only with a negative limit, i.e. by
  default in v5).
* No occurrence: `[s]`; empty input: `[""]`.
* Default limit: **0 in v1–4**, **−1 in v5** (`'a,b,'.split(',')` = `["a", "b", ""]` in v5).
* v1–3 return a legacy array (keys 0..n−1).

### 4.8 `toLower(s)`, `toUpper(s)` → string
Java `toLowerCase()`/`toUpperCase()` with the JVM default locale: full Unicode case mapping,
the length may change (`toUpper("ß")` = `"SS"`) (`StringClass.java:122-130`). **Open:** the
production locale (only Turkish/Azeri/Lithuanian locales differ from the root mapping);
implement the root-locale mapping.

### 4.9 `trim(s) → string`
Removes leading and trailing code units ≤ U+0020 (ASCII controls and space only — not Unicode
whitespace such as U+00A0) (`StringClass.java:142-144`). Not in the official list but
registered in all versions.

### 4.10 `codePointAt(s[, i]) → integer`
`StringClass.java:18-28`. One argument: the code point at index 0, or **0** for an empty string.
Two arguments: 0 if `i < 0` or `i ≥ length`; otherwise the code point starting at `i` (a high
surrogate followed by a low surrogate yields the combined supplementary code point; a lone or
trailing low surrogate yields its own value).

### 4.11 `fromCodePoint(c) → string | null`
The 1- or 2-unit string encoding code point `c`; `null` if `c < 0`, `c > 0x10FFFF` or `c` is a
surrogate (0xD800–0xDFFF) (`StringClass.java:30-34`). v5: `String.fromCodePoint(c)` (no method
form).

## 5. Array functions — v4+ arrays (`standardClass` "Array")

Registered at `LeekFunctions.java:177-256`, implemented as methods of
`values/ArrayLeekValue.java` (receiver = first argument). Unless marked **v4+** a function also
exists in v1–3 with the legacy semantics of §6. In v5 the free forms are removed; use
`a.f(…)` (name or alias given in brackets) or `Array.f(a, …)`.

General rules for v4 arrays:
* Indices are converted with *to-integer* (32-bit truncation is applied where noted).
  "Negative index normalisation" means `i < 0 → i + size`.
* "Logs `ARRAY_OUT_OF_BOUND`" = non-fatal error log with parameters (index, size)
  (`ArrayLeekValue.java:489-494`).
* Functions documented as returning a *new* array never alias the input array, but elements
  are shared (no deep copy).
* Callbacks receive `(value, index, array)` unless stated otherwise (§1.7).
* Element equality flavours: §1.8.
* Functions that mutate return `null` unless stated.

### 5.1 `count(a) → integer`
Number of elements. (`ArrayLeekValue.java:200-202`)

### 5.2 `isEmpty(a) → boolean`
`count(a) == 0`. [v5 method name `isEmpty`]

### 5.3 `push(a, v)` — mutates
Appends `v` (no copy). (`ArrayLeekValue.java:686-690`)

### 5.4 `pushAll(a, b)` — mutates
Appends all elements of array `b` in order (`pushAll(a, a)` doubles `a`). `b` must be an array
(§1.3). (`ArrayLeekValue.java:698-703`)

### 5.5 `unshift(a, v)` — mutates
Inserts `v` at index 0. (`ArrayLeekValue.java:712-717`)

### 5.6 `insert(a, v, position)` — mutates
Note the argument order (array, **element**, position). Negative `position` is normalised
once; then `0 ≤ position ≤ size` inserts before that index (`position == size` appends);
otherwise logs `ARRAY_OUT_OF_BOUND` (index reported after normalisation) and leaves `a`
unchanged. (`ArrayLeekValue.java:719-730`)

### 5.7 `pop(a) → any` — mutates
Removes and returns the last element. Empty array: logs `ARRAY_OUT_OF_BOUND` (index 0) and
returns `null`. (`ArrayLeekValue.java:1055-1062`)

### 5.8 `shift(a) → any` — mutates
Removes and returns the first element. Empty array: logs `ARRAY_OUT_OF_BOUND` (index 0) and
returns `null`. (`ArrayLeekValue.java:1064-1072`)

### 5.9 `remove(a, index) → any` — mutates
Removes the element at `index` and returns it. **No negative normalisation**: any index
outside `[0, size)` (including negatives) logs `ARRAY_OUT_OF_BOUND` and returns `null`
(`remove(r, 55)` → null, `test:TestArray.java:958-960`). The index is truncated to 32 bits.
(`ArrayLeekValue.java:577-588`)

### 5.10 `removeElement(a, v)` — mutates
Removes the **first** element natively equal to `v` (§1.8: `1` does not match `1.0`, arrays
match only themselves); nothing happens if absent. (`ArrayLeekValue.java:670-676`)

### 5.11 `arrayRemoveAll(a, v)` — **v4+**, mutates [`removeAll`]
Removes **every** element natively equal to `v` (null matches null), preserving the order of
the others. (`ArrayLeekValue.java:983-989`)

### 5.12 `arrayClear(a) → array` — **v4+**, mutates [`clear`]
Empties `a` and returns **`a` itself**. (`ArrayLeekValue.java:1081-1085`)

### 5.13 `fill(a, v[, size])` — mutates
`ArrayLeekValue.java:732-753`.
* Without `size`: every existing element becomes `v`.
* `size ≥ count(a)`: every existing element becomes `v` and the array is extended with `v`
  up to `size` elements.
* `size < count(a)`: only the first `size` elements are overwritten (negative size → nothing);
  the array is not truncated.
* `size > 2^31 − 1` is the fatal error `OUT_OF_MEMORY` (before any change); RAM accounting may
  also raise `OUT_OF_MEMORY` for large sizes (`test:TestArray.java:1096-1102`).

### 5.14 `reverse(a)` — mutates
Reverses in place. (`ArrayLeekValue.java:664-668`)

### 5.15 `sort(a[, order])` — mutates
`ArrayLeekValue.java:596-627`. In-place stable TimSort with the *sort order* of §1.9.
`order` is converted to integer: `SORT_DESC` (1) → descending (the comparator is reversed —
equal elements keep their relative order); **2 → random shuffle** (same as `shuffle`); any
other value (including `SORT_ASC` 0) → ascending.

### 5.16 `shuffle(a)` — mutates
Random permutation, §1.11 (one draw from the AI generator, then Java `Collections.shuffle` with
a fresh `java.util.Random`). The draw happens even for an empty array in v4; the legacy (v1–3)
implementation returns early on an empty array without drawing
(`ArrayLeekValue.java:409-412,608-617`, `LegacyArrayLeekValue.java:842-848`).

### 5.17 `arraySort(a[, comparator]) → array` [`sorted`]
Returns a **sorted copy**; `a` is unchanged (`ArrayLeekValue.java:629-662`).
* Without comparator: ascending *sort order*.
* With `comparator(x, y)`: TimSort on a copy, the comparator result `r` mapped to an int
  sign: a real → sign of `r` (NaN → 0); any other value → *to-integer* truncated to **32 bits**
  (so `true` → 1, `null` → 0, `2^32` → 0, a string → its numeric value or its length).
  Errors raised by the comparator propagate unchanged. Inconsistent comparators: §1.9.

### 5.18 `search(a, v[, start]) → integer`
`ArrayLeekValue.java:531-564`.
* 2 arguments: index of the first element **strictly equal** (`===`) to `v`, or **−1**.
  Structural for nested arrays (`search([[1]], [1])` finds it).
* 3 arguments: scan from `start` clamped to `[0, size]` (v5: before any narrowing, a start of 2³²
  is past the end; up to v4 converted to int first, 2³² is 0) using **native** equality (§1.8) until v4, strict equality in v5 (LeekScript
  `87f304f`); index or −1. Quirk: until v4 the two forms use different equalities (e.g. with 3
  arguments `1` does not match `1.0` and `[1]` matches only the same array). `arrayRemoveAll`
  and `mapRemoveAll` follow the same rule (v5: strict equality).
* v1–3 return a key or `null` instead (§6).

### 5.19 `inArray(a, v) → boolean`
True iff some element is **strictly equal** to `v`. (`ArrayLeekValue.java:1043-1053`)

### 5.20 `join(a, glue) → string`
Elements converted with the *string* rendering (strings raw, nested containers rendered with
quotes inside, §1.10) separated by `glue` (converted with *to-string*). Empty array → `""`.
Result longer than 2^25 units → fatal `OUT_OF_MEMORY`. (`ArrayLeekValue.java:414-427`)

### 5.21 `sum(a) → real`, `average(a) → real`
Every element converted with *to-real* (§1.3: strings parse or count their length, booleans
1/0, nested containers their size, null 0) and added left to right in double precision.
`sum` returns the sum (`0.0` for empty). `average` returns `0.0` **whenever the sum is exactly
0** (including the empty array — no NaN), else `sum / count`.
(`ArrayLeekValue.java:756-774`)

### 5.22 `arrayMin(a)`, `arrayMax(a) → any` [`min`, `max`]
`null` for an empty array; otherwise the first minimal/maximal element under the *min/max
order* of §1.9 (no copy). (`ArrayLeekValue.java:776-798`)

### 5.23 `arraySlice(a, start[, end[, stride]]) → array` — **v4+** [`slice`]
`ArrayLeekValue.java:815-862`. A new array; same semantics as the `a[start:end:stride]` syntax.
* `start`/`end` may be `null` (= omitted); otherwise *to-integer* (32-bit). `stride` (integer)
  0 is treated as 1.
* stride > 0: start null → 0; negative start normalised then clamped to ≥ 0. end null → size;
  negative end normalised then clamped to ≤ size. Takes `start, start+stride, …` while `< end`.
* stride < 0: start null → size − 1; negative normalised then clamped to ≤ size − 1. end null →
  −1 (i.e. through index 0); negative end normalised then clamped to ≥ −1. Takes
  `start, start+stride, …` while `> end`.
* Examples (`test:TestArray.java:1116-1155`): `([1..8], 1, 3)` → `[2, 3]`; `(-5, -1)` →
  `[4, 5, 6, 7]`; `(-1, 1, -1)` → `[8, 7, 6, 5, 4, 3]`; `(50, null, -1)` → all reversed;
  `(null, -50)` → `[]`.
* Replaces `subArray` (v1–3).

### 5.24 `arrayGet(a, index[, default]) → any` — **v4+** [`get`]
Negative index normalised; outside `[0, size)` returns `default` (or `null`) **without**
logging an error. (`ArrayLeekValue.java:479-487`)

### 5.25 `arrayConcat(a, b) → array` [`concat`]
New array: elements of `a` then of `b`. (`ArrayLeekValue.java:1074-1079`)

### 5.26 `arrayMap(a, f) → array` [`map`]
New array of `f(value, index, a)` for each index in order. The loop re-reads the current size
each step: elements pushed onto `a` by the callback are visited too, removals shorten the
loop. (`ArrayLeekValue.java:806-813`)

### 5.27 `arrayFilter(a, f) → array` [`filter`]
New array of the elements for which `f(value, index, a)` is truthy, in order.
(`ArrayLeekValue.java:932-942`)

### 5.28 `arrayFind(a, f) → any` — **v4+** [`find`]
First element for which `f(value, index, a)` is truthy, else `null`. Stops at the first match.
(`ArrayLeekValue.java:944-955`)

### 5.29 `arraySome(a, f)`, `arrayEvery(a, f) → boolean` — **v4+** [`some`, `every`]
Short-circuit existential / universal test of `f(value, index, a)`; empty array → false / true.
(`ArrayLeekValue.java:957-981`)

### 5.30 `arrayIter(a, f)` [`iter`]
Calls `f(value, index, a)` for each element in order; returns null.
(`ArrayLeekValue.java:869-875`)

### 5.31 `arrayFoldLeft(a, f, init) → any` [`foldLeft`]
`acc = init; for i ascending: acc = f(acc, value_i, i, a)`; returns `acc` (init not copied).
(`ArrayLeekValue.java:877-884`)

### 5.32 `arrayFoldRight(a, f, init) → any` [`foldRight`]
`acc = init; for i descending: acc = f(value_i, acc, i, a)` — note the **element first,
accumulator second** order. (`ArrayLeekValue.java:886-893`)

### 5.33 `arrayPartition(a, f) → array` [`partition`]
Returns a 2-element array `[accepted, rejected]` (both new arrays, original order) according
to the truthiness of `f(value, index, a)`. (`ArrayLeekValue.java:895-909`)

### 5.34 `arrayFlatten(a[, depth]) → array` [`flatten`]
New array; `depth` defaults to 1. Each element that is a (v4) array is replaced by its own
elements, recursively while depth remains (`depth ≤ 0` → plain copy); maps, sets and other
values are kept as elements. (`ArrayLeekValue.java:911-930`)

### 5.35 `arrayRandom(a[, count]) → array` — **v4+** [`random`]
A new array of `min(count, size)` distinct-position elements in random order (count defaults
to 1, negative → 0, truncated to 32 bits): a copy of `a` is shuffled as in §1.11 and
truncated. Always consumes one draw from the AI generator, even for empty arrays or count 0.
(`ArrayLeekValue.java:1030-1041`)

### 5.36 `arrayFrequencies(a) → map` — **v4+** [`frequencies`]
New map `element → number of occurrences` (integer), keys in order of first occurrence,
grouping by native equality (§1.8). (`ArrayLeekValue.java:991-994`, `MapLeekValue.java:172-178`)

### 5.37 `arrayChunk(a, size) → array` — **v4+** [`chunk`]
New array of consecutive chunks (new arrays). Chunk length = `max(1, min(count(a), size))`
(so 0 or negative → 1, larger than the array → one chunk); the last chunk may be shorter;
empty array → `[]`. The chunk count is computed as a 32-bit **float** ceiling of
`count / chunkLength` (**Open:** precision loss above 2^24 elements — unreachable under the RAM
limit). (`ArrayLeekValue.java:996-1007`)

### 5.38 `arrayUnique(a) → array` — **v4+** [`unique`]
New array keeping the first occurrence of each natively-distinct element (§1.8: `1` and `1.0`
are both kept). (`ArrayLeekValue.java:1009-1016`)

### 5.39 `arrayRotate(a, n) → array` — **v4+** [`rotate`]
New array rotated **right** by `n` (element at index i moves to `(i + n) mod size`); negative
`n` rotates left; any `n` reduced modulo size; empty → `[]`.
(`ArrayLeekValue.java:1019-1028`)

### 5.40 `arrayToSet(a) → set` [`toSet`]
New set of the elements in order, deduplicated by native equality.
(`ArrayLeekValue.java:1087-1090`) **Open:** no version gate is registered, but no legacy-array
implementation exists, so in v1–3 the call is not usable (expected to fail at compilation).

### 5.41 `subArray(a, start, end)`, `assocReverse(a)`, `assocSort`, `keySort`, `removeKey`
v1–3 only; see §6. In v4 they are `REMOVED_FUNCTION(_REPLACEMENT)` (`subArray` →
`arraySlice`, `removeKey` → `mapRemove`).

## 6. Legacy arrays (v1–3)

`values/LegacyArrayLeekValue.java`. A legacy array is an ordered sequence of `(key, value)`
elements with a hash index. Keys are integers or strings (objects as keys are kept as is).
Key normalisation (`transformKey`): integers and strings as is; anything else converted with
*to-integer* (reals truncated, booleans 1/0, null 0). The array tracks a *next index*
(1 + largest integer key ever inserted). **Reindexing** renumbers the integer-keyed elements
0, 1, 2… in sequence order, leaving string keys untouched (`LegacyArrayLeekValue.java:1488-1511`).
In **v1** values are copied on insertion (`push`, `unshift`, `fill`, `pushAll`, element writes
clone their value; arrays have value semantics).

Functions returning arrays call dedicated `_v1_3` implementations producing legacy arrays
(`JavaWriter.java:1033-1037`). Wrong-type array arguments are replaced by an empty legacy array
after logging (§1.3).

### 6.1 Element access / mutation
* `count`, `isEmpty`: element count.
* `push(a, v)`: appends with key = next index (v1 clones `v`). `pushAll(a, b)`: pushes every
  value of `b` in order (string keys of `b` are **not** preserved).
* `unshift(a, v)`: inserts at the front then reindexes.
* `insert(a, v, pos)`: `pos < 0` → nothing; `pos ≥ count` → push; `pos == 0` → unshift;
  otherwise inserted before the `pos`-th element (by position) then reindexed
  (`LegacyArrayLeekValue.java:1161-1192`).
* `remove(a, pos)`: removes the element at **position** `pos` (not key), reindexes, returns its
  value; `pos` out of range (incl. negative) → `null`, no error (`:467-471,747-776`).
* `removeKey(a, key)` (v1–3; v4 → `mapRemove`): removes the element with that key, **no
  reindex**, returns null (`:473-477`).
* `removeElement(a, v)`: removes the first element whose value has the same type id as `v` and
  is loosely equal (§1.8); **no reindex** (`[0:"a", 1:"b", 3:"d"]` after removing `"c"`,
  `test:TestArray.java:1015`).
* `pop(a)`: removes the last element (by position), returns it; empty → `null`, no error.
* `shift(a)`: removes the first element, reindexes, returns it; empty → `null`, no error.
* `fill(a, v[, n])`: for keys 0..n−1 (default n = current count) sets `a[k] = v`, creating
  missing keys at the end; other elements untouched; v1 clones `v` (`:1215-1225`).
* `reverse(a)`: reverses the sequence then reindexes integer keys.
* `assocReverse(a)` (v1–3 only): reverses the sequence keeping keys
  (`[2 : 3, 1 : 2, 0 : 1]`).

### 6.2 Search / aggregates
* `search(a, v)`: key of the first element **strictly equal** to `v`, or **`null`**.
* `search(a, v, start)`: scans elements whose *position* ≥ `start`; match = same type id and
  loose equality; returns the key or `null` (`:725-741`).
* `inArray(a, v)`: some element **loosely** equal (`:684-698`).
* `join`, `sum`, `average`: as v4, over values in sequence order.
* `arrayMin`, `arrayMax`: as v4 (min/max order), but the result is passed through `clone`
  (depth 1 — a shallow copy if it is a legacy array) (`:798-826`).

### 6.3 Sorting
`sort(a[, order])` (`LegacyArrayLeekValue.java:842-890`) maps `order`:
0 (`SORT_ASC`) → ascending by value then **reindex**; 1 (`SORT_DESC`) → descending then
reindex; 2 → shuffle (§1.11) then reindex; 3 → ascending by value keeping keys (= `assocSort`);
4 → descending keeping keys; 5 → ascending by key (= `keySort`); 6 → descending by key; any
other value → **descending** by value keeping keys.
Value comparison: v1 order or v2–3 order of §1.9. Key comparison: integer keys ordered
numerically before string keys, strings by code units (string vs integer → string is
greater).
* `assocSort(a[, order])` (v1–3): order 0 (default) ascending, anything else descending; keys kept.
* `keySort(a[, order])` (v1–3): order 1 descending, anything else (default 0) ascending.
* `shuffle(a)`: = `sort(a, 2)`.
* `arraySort(a)` → a clone (depth 1; v1 deep) sorted ascending and reindexed.
* `arraySort(a, f)`: arity of `f` decides: 2 parameters → `f(v1, v2)`; 4 parameters →
  `f(k1, v1, k2, v2)`; any other arity → returns `null`. The comparator result goes through
  *to-integer* truncated to 32 bits (a real `0.5` counts as 0 — unlike v4's sign).
  Reindexing happens only if the keys were exactly 0..n−1 in order before sorting
  (`:893-987`).

### 6.4 Higher-order functions (arity-dispatched)
`f`'s declared parameter count decides the call shape (`LegacyArrayLeekValue.java:1256-1442`):
* `arrayMap(a, f)`: new legacy array with the **same keys**; arity ≥ 2 → `f(key, value)`,
  else `f(value)`. In v1 the value is passed by reference (a callback declaring `@v` can
  mutate the source).
* `arrayFilter(a, f)`: arity 1 → `f(value)`, 2 → `f(key, value)`, other arity → empty result.
  v2–3: kept values are **pushed** (reindexed result). v1: kept elements keep their keys
  (`[5 : 6, 6 : 7, …]`, historical bug preserved, `test:TestArray.java:785-789`).
* `arrayIter(a, f)`: arity 1 → `f(value)`, 2 → `f(key, value)`, other arity → nothing; v1 passes
  values by reference.
* `arrayPartition(a, f)`: arity 1/2 as above; returns `[accepted, rejected]`, both keeping the
  original keys; other arity → empty legacy array.
* `arrayFoldLeft(a, f, init)`: `acc = clone(init)` (depth 1), then `acc = f(acc, value)` in order.
* `arrayFoldRight(a, f, init)`: `acc = clone(init)`, then `acc = f(value, acc)` from the end.
* `arrayFlatten(a[, depth])`: values pushed (new integer keys), recursion into legacy arrays.
* `arrayConcat(a, b)`: same as the `+` operator: a new legacy array where elements with
  string keys are set by key (later wins) and integer-keyed elements are pushed, first from `a`
  then from `b` (`AI.java:1733-1746,1781-1791`).

### 6.5 `subArray(a, start, end) → legacy array | null` (v1–3)
Elements at positions `start..end` **inclusive**, each cloned (depth 1), pushed into a new
array; `null` if `start < 0`, `end < start` or `end ≥ count` (`:1194-1209`). Removed in v4
(→ `arraySlice`, whose end is exclusive).

## 7. Map functions (v4+, `standardClass` "Map")

Registered at `LeekFunctions.java:261-300` (all `setMinVersion(4)` except the v1–3 legacy
`assocSort`, `keySort`, `removeKey` which take legacy arrays and are documented in §6),
implemented in `values/MapLeekValue.java`. v1–3 calls are `FUNCTION_NOT_AVAILABLE`; v5 uses
methods/`Map.f`. Keys use **native equality** (§1.8): `1` and `1.0` are different keys,
arrays/objects are keyed by identity. Iteration order = insertion order; overwriting an
existing key keeps its position. Callbacks receive `(value, key, map)`.

### 7.1 `mapSize(m) → integer` [`size`], `mapIsEmpty(m) → boolean` [`isEmpty`]

### 7.2 `mapGet(m, key[, default]) → any` [`get`]
Value stored at `key`; if the key is **absent**, `default` (or `null`). A key present with a
`null` value returns `null`, not the default. (`MapLeekValue.java:140-152`)

### 7.3 `mapPut(m, key, value) → any` [`put`] — mutates
Inserts or overwrites. Returns **`value`** in v4; in v5 returns the **previous** value at that
key (or `null`) (`MapLeekValue.java:117-130`).

### 7.4 `mapPutAll(m, other)` [`putAll`] — mutates
Copies every entry of `other` into `m`, **overwriting** existing keys (they keep their
position), new keys appended in `other`'s order. (`MapLeekValue.java:132-138`)

### 7.5 `mapMerge(m1, m2) → map` [`merge`]
New map: a copy of `m1`, then the entries of `m2` whose key is **absent** from `m1` (left side
wins, unlike `mapPutAll`). (`MapLeekValue.java:521-526`)

### 7.6 `mapRemove(m, key) → any` [`remove`] — mutates
Removes the key, returns its former value or `null`. (`MapLeekValue.java:436-438`)

### 7.7 `mapRemoveAll(m, value)` [`removeAll`] — mutates
Removes every entry whose value is natively equal to `value` (null matches null).
(`MapLeekValue.java:440-449`)

### 7.8 `mapReplace(m, key, value) → any` [`replace`] — mutates
Only if `key` is present: sets the value and returns the previous one; otherwise no change and
`null`. (`MapLeekValue.java:451-453`)

### 7.9 `mapReplaceAll(m, other)` [`replaceAll`] — mutates
For each entry of `other` (in its order), `mapReplace` into `m` (absent keys ignored).
(`MapLeekValue.java:455-461`)

### 7.10 `mapFill(m, value)` [`fill`] — mutates
Every existing key gets `value`. (`MapLeekValue.java:463-469`)

### 7.11 `mapClear(m) → map` [`clear`] — mutates
Empties and returns `m` itself.

### 7.12 `mapKeys(m) → array` [`keys`], `mapValues(m) → array` [`values`]
New arrays in insertion order. (`MapLeekValue.java:335-351`)

### 7.13 `mapKeySet(m) → set` [`keySet`]
New, independent set of the keys in insertion order (later changes to either do not affect the
other). (`MapLeekValue.java:341-346`)

### 7.14 `mapContainsKey(m, key) → boolean` [`containsKey`]
Native key lookup.

### 7.15 `mapContains(m, value) → boolean` [`contains`]
True iff some value is **natively** equal to `value` (`1` does not match `1.0`).
(`MapLeekValue.java:534-537`)

### 7.16 `mapSearch(m, value) → any` [`search`]
Key of the first entry whose value is **strictly equal** (`===`, structural for containers)
to `value`, else `null`. (`MapLeekValue.java:418-430`)

### 7.17 `mapSum(m) → real` [`sum`], `mapAverage(m) → real` [`average`]
As `sum`/`average` over the values (to-real; average `0.0` when the sum is 0 or the map is
empty). (`MapLeekValue.java:371-389`)

### 7.18 `mapMin(m)`, `mapMax(m) → any` [`min`, `max`]
`null` if empty, else the min/max **value** under the min/max order of §1.9.
(`MapLeekValue.java:391-416`)

### 7.19 `mapIter(m, f)` [`iter`]
Calls `f(value, key, m)` for each entry. Structural modification of `m` inside `f` is a host
concurrent-modification error (§1.12). (`MapLeekValue.java:363-369`)

### 7.20 `mapMap(m, f) → map` [`map`]
New map with the same keys (same order) and values `f(value, key, m)`.
(`MapLeekValue.java:353-361`)

### 7.21 `mapFilter(m, f) → map` [`filter`]
New map of the entries for which `f(value, key, m)` is truthy. (`MapLeekValue.java:508-519`)

### 7.22 `mapEvery(m, f)`, `mapSome(m, f) → boolean` [`every`, `some`]
Short-circuit tests of `f(value, key, m)`; empty map → true / false. (`MapLeekValue.java:471-497`)

### 7.23 `mapFold(m, f, init) → any` [`fold`]
`acc = init; for each entry: acc = f(acc, value, key, m)`. (`MapLeekValue.java:499-506`)

## 8. Set functions (`standardClass` "Set")

Registered at `LeekFunctions.java:305-331`, implemented in `values/SetLeekValue.java`. No
minimum version (sets and these functions exist from v1; v1–3 `setToArray` returns a legacy
array). v5 removes the free forms (methods / `Set.f`) and adds the v5-only helpers of §8.4.
Elements use native equality (§1.8); iteration order = insertion order. Wrong-type set
arguments silently return the default (§1.3/§1.4). Set callbacks receive `(element, set)` —
**no index**.

### 8.1 Membership and mutation
* `setPut(s, v) → boolean` [`put`]: adds `v`; true iff it was absent.
* `setPutAll(s, other)` [`putAll`]: adds all elements of `other` in order; returns null.
* `setRemove(s, v) → boolean` [`remove`]: true iff it was present.
* `setClear(s) → set` [`clear`]: empties and returns `s` itself.
* `setContains(s, v) → boolean` [`contains`]; `setSize(s) → integer` [`size`];
  `setIsEmpty(s) → boolean` [`isEmpty`].
(`SetLeekValue.java:179-211,232-238`)

### 8.2 Set algebra (new sets)
* `setIsSubsetOf(a, b) → boolean` [`isSubsetOf`]: every element of `a` is in `b` (empty `a` → true).
* `setUnion(a, b)` [`union`]: elements of `a` in order, then those of `b` not already present.
* `setIntersection(a, b)` [`intersection`]: elements of `a` (in `a`'s order) also in `b`.
* `setDifference(a, b)` [`difference`]: elements of `a` not in `b`.
* `setDisjunction(a, b)` [`disjunction`]: symmetric difference — elements of `a` not in `b`
  (in `a`'s order), then elements of `b` not in `a` (in `b`'s order).
(`SetLeekValue.java:213-280`)

### 8.3 Conversion / higher order
* `setFilter(s, f) → set` [`filter`]: elements for which `f(element, s)` is truthy.
* `setToArray(s) → array` [`toArray`]: elements in order (legacy array in v1–3).
(`SetLeekValue.java:282-303`)

### 8.4 v5-only set helpers (`setMinVersion(5)`, `LeekFunctions.java:323-331`)
Not in the official list. `setSum`/`setAverage` [`sum`/`average`] (to-real, average 0.0 when
the sum is 0), `setMin`/`setMax` [`min`/`max`] (min/max order, null if empty), `setEvery`/
`setSome` [`every`/`some`] with `f(element, s)`, `setFold(s, f, init)` [`fold`] with
`acc = f(acc, element, s)`, `setIter(s, f)` [`iter`] with `f(element, s)`, `setToMap(s)`
[`toMap`] → map `0 → first element, 1 → second, …` (`SetLeekValue.java:305-406`).

## 9. Interval functions (`standardClass` "Interval")

Registered at `LeekFunctions.java:338-390`, implemented in `values/IntegerIntervalLeekValue.java`
and `values/RealIntervalLeekValue.java`. Available from v1 (free form in every version,
including v5; v5 adds the method aliases in brackets and `Interval.f`).

Model: an interval has `from`, `to` and two closedness flags. Integer intervals use 64-bit
bounds where `Long.MIN_VALUE` / `Long.MAX_VALUE` stand for −∞ / +∞; real intervals use
±Infinity. Constructing an interval that is closed on an infinite bound is the fatal error
`INTERVAL_INFINITE_CLOSED` (`IntegerIntervalLeekValue.java:63-75`). Interval literal syntax
(which literals give integer vs real intervals, `[..]` = empty, `]..[` = unbounded) belongs to
the language spec. Wrong-type interval arguments silently give the default (§1.4).

Definitions used below: an interval is **empty** iff `to < from`, or `from == to` and not both
ends closed (`:136-139`; same for reals with NaN comparisons false). Left-bounded iff `from` is
not the −∞ marker, right-bounded iff `to` is not +∞, bounded iff both. For integer intervals the
**first element** is `from` (closed) or `from + 1` (open) and the **last element** is `to`
(closed) or `to − 1` (open).

### 9.1 `intervalMin(i)` [`min`], `intervalMax(i)` [`max`]
Return `from` / `to` as stored (integer → integer, real → real), regardless of closedness or
emptiness: `intervalMin([1..0])` = 1; an unbounded integer end returns ±2^63 bound values;
real unbounded ends return ±∞ (`:117-127`, `RealIntervalLeekValue.java:106-112`).

### 9.2 `intervalSize(i)` (no method alias)
The **span `to − from`**, not an element count: integer → empty 0, unbounded
`Long.MAX_VALUE`, otherwise `to − from` (overflow → `Long.MAX_VALUE`), closedness ignored
(`intervalSize([1..10])` = 9, `intervalSize(]1..5[)` = 4); real → empty 0.0, unbounded +∞,
otherwise `to − from` (`IntegerIntervalLeekValue.java:129-134`, `RealIntervalLeekValue.java:114-118`).
The registry comment calls the sign convention a pre-existing bug, which is why v5 has no
method alias for it (`LeekFunctions.java:346-351`).

### 9.3 Predicates → boolean
`intervalIsEmpty` [`isEmpty`], `intervalIsBounded` [`isBounded`], `intervalIsLeftBounded`
[`isLeftBounded`], `intervalIsRightBounded` [`isRightBounded`], `intervalIsClosed` [`isClosed`]
(both ends closed), `intervalIsLeftClosed` [`isLeftClosed`], `intervalIsRightClosed`
[`isRightClosed`] — direct reads of the definitions above (closedness flags are reported even
for empty intervals).

### 9.4 `intervalContains(i, x) → boolean` [`contains`]
`x` is used as an integer when it is an integer, otherwise converted to real
(`IntervalLeekValue.java:31-36`). Test: `from < x` (or `≤` if left-closed) and `x < to` (or `≤`
if right-closed), comparing integer bounds with a real `x` in double precision.
Special cases: integer interval with unbounded left end contains `Long.MIN_VALUE` and `-∞`;
unbounded right end contains `Long.MAX_VALUE` and `+∞`; real interval contains `±∞` when that
end is infinite (`IntegerIntervalLeekValue.java:177-189`, `RealIntervalLeekValue.java:160-169`).

### 9.5 `intervalAverage(i) → real` [`average`]
Empty → NaN. Bounded integer: `(first + last) / 2.0`. Bounded real: `(from + to) / 2`
(closedness ignored). Only left-bounded → +∞; only right-bounded → −∞; unbounded both ways → NaN.
(`IntegerIntervalLeekValue.java:191-209`, `RealIntervalLeekValue.java:171-190`)

### 9.6 `intervalIntersection(a, b) → interval` [`intersection`]
Result kind: integer if both are integer, otherwise real (integer infinite markers become
±∞). If `a` is empty → a copy of `a`; else if `b` is empty → a copy of `b`; otherwise
`[max(from), min(to)]` where the left flag is `b`'s if `a.from < b.from` else **`a`'s** (so on
equal bounds the left operand's flag wins, not their conjunction) and the right flag is `a`'s if
`a.to < b.to` else **`b`'s**. The result may be empty (`intervalIntersection([1..2], [-1..0])`
prints `[1..0]`) (`IntegerIntervalLeekValue.java:211-237`, `RealIntervalLeekValue.java:192-218`).

### 9.7 `intervalCombine(a, b) → interval` [`combine`]
Smallest interval covering both (gaps are filled — not a union). If `a` empty → copy of `b`; if
`b` empty → copy of `a`; otherwise `[min(from), max(to)]`, left flag `a`'s if `a.from < b.from`
else `b`'s, right flag `b`'s if `a.to < b.to` else `a`'s. Kind as for intersection.
(`IntegerIntervalLeekValue.java:239-265`, `RealIntervalLeekValue.java:220-246`)

### 9.8 `intervalToArray(i[, step]) → array` [`toArray`]
* Unbounded interval: logs `CANNOT_ITERATE_UNBOUNDED_INTERVAL` and returns `null`.
* `step` defaults to 1; `step == 0` is treated as 1.
* Integer interval, integer step: if step > 0, `first, first+step, …` while `≤ last`; if
  step < 0, `last, last+step, …` while `≥ first`; the loop stops before the counter would
  overflow (`IntegerIntervalLeekValue.java:280-344`). Empty → `[]`.
* Integer interval, **real** step: same bounds (first/last), but the counter is a double and
  the elements are reals (`intervalToArray([1..2], 0.8)` = `[1.0, 1.8]`) (`:346-370`).
* Real interval (any step, converted to real): iterates from `from` to `to` **ignoring
  closedness** (`intervalToArray(]1.0..2.0[)` would include 1.0 and 2.0); elements are reals;
  negative step iterates from `to` downward (`RealIntervalLeekValue.java:252-276`). No guard
  against a step too small to change the counter (the loop then runs until the RAM/ops limit).
* v1–3: returns a legacy array; for an integer interval with a real step the v1–3
  implementation ignores closedness (iterates `from..to`) (`IntegerIntervalLeekValue.java:372-398`).
* Calls through a function value may select the real-step implementation (§1.6).

### 9.9 `intervalToSet(i[, step]) → set` [`toSet`]
As `intervalToArray` but collecting into a set; the real-step loops stop as soon as
`x + step == x` (`IntegerIntervalLeekValue.java:400-466`, `RealIntervalLeekValue.java:306-337`).

## 10. JSON (`standardClass` "JSON")

`LeekFunctions.java:395-396`, `classes/JSONClass.java`, `util/Json.java` (Jackson). Free
forms in every version; v5 also `JSON.encode` / `JSON.decode`.

### 10.1 `jsonEncode(value) → string` [`JSON.encode`]
Builds a JSON tree (`AI.java:2253-2285`) then serialises it compactly (no spaces):
* null → `null`; booleans; integers in decimal; big integers → **all** digits as a JSON number;
  reals → Jackson's double output (Java `Double.toString` digits, e.g. `54.123`, `1.0E10`).
  **Open:** non-finite reals (Jackson default writes `NaN`/`Infinity`/`-Infinity` as quoted
  strings; verify).
* strings → JSON string literals; Jackson escapes `"` and `\` and control characters below
  U+0020 (`\n \t \r \b \f`, others `\u00XX`); non-ASCII characters are written raw.
* v4 arrays → JSON arrays in order.
* maps → JSON objects whose keys are the *string* rendering of each key, **sorted** by code
  units (keys that render identically collapse, the later one wins) (`MapLeekValue.java:630-646`).
* plain objects → JSON objects with field names sorted (`ObjectLeekValue.java:568-586`).
* class instances → every declared field (own class first, then superclasses, in declaration
  order), unsorted (`AI.java:307-334`), private ones included until v4; v5: the public fields
  only. No internal object id in any version (LeekScript `bcc97d9`, oracle).
* legacy arrays (v1–3): if keys are exactly 0..n−1 in order → JSON array, else JSON object with
  `key.toString()` names in sequence order (`LegacyArrayLeekValue.java:565-589`).
* real intervals → `{}`. **Open:** sets, integer intervals, functions and classes are handed to
  Jackson as plain host objects: sets probably become arrays (elements serialised by Jackson,
  not by the LeekScript rules), the others either serialise reflectively or fail; a failure
  logs `Cannot encode object "…"` (as an ERROR console line, not a system error) and returns `""`.
* Shared references are re-encoded at each occurrence; a **cycle** (a container already on the
  current path) encodes as `null`.
* Output longer than 2^25 characters → ERROR log `Cannot encode object: JSON longer than …`
  and result `""` (`JSONClass.java:12-31`, `test:TestJSON.java:177`).
Examples: `jsonEncode('hello')` = `"hello"` (with the quotes), `jsonEncode({a: 1, b: 2})` =
`{"a":1,"b":2}`, `jsonEncode([1, 2, 3])` = `[1,2,3]`.

### 10.2 `jsonDecode(json) → any` [`JSON.decode`]
`JSONClass.java:41-61`, `LeekValueManager.java:30-104`. Lenient Jackson parser: single-quoted
strings and unquoted property names are accepted; maximum nesting depth **64**.
* JSON null → null; true/false; strings; numbers: integers fitting 32 bits or 64 bits →
  integer; **integers beyond 64 bits → logs `INVALID_OPERATOR` (system error) and that value
  becomes `null`**; any number with a fraction or exponent → real.
* arrays → v4 arrays (legacy arrays in v1–3).
* objects → **v4+: a plain `Object`** (not a map!) whose fields are inserted in **sorted key
  order**; v1–3: a legacy array with string keys in sorted order. Duplicate keys: last wins
  (Jackson tree semantics).
* Any parse failure (syntax error, depth > 64, host stack/memory failure) → ERROR console line
  `Cannot parse json "<first 200 chars>…"` and result `null` (not a system error code).
* `jsonDecode('')` → `null`. **Open:** whether the empty string logs the parse error, and how
  trailing content after a complete value (`"1 2"`) is treated.

## 11. System functions (`standardClass` "System")

`LeekFunctions.java:421-435`, `classes/SystemClass.java`. Free forms in every version (v5 also
`System.f`).

### 11.1 `debug(v)`, `debugW(v)`, `debugE(v)`, `debugC(v, color)`
Render `v` with the *string* rendering (§1.10; top-level strings unquoted, nested strings
quoted) and append it to the AI console as a standard / warning / error line; `debugC` uses a
standard line with an explicit colour (integer, truncated to 32 bits, typically from
`getColor`). Return `null`. The host caps total log size (500 000 characters per AI log,
`AILog.java:21-37`) — beyond that lines are dropped. (`SystemClass.java:35-61`)

### 11.2 `getOperations() → integer`
Operations consumed so far by the current AI execution (the counter is reset at the start of
each fight turn by the generator). Charges applied after the enclosing statement's evaluation
are not yet included (see the operations document). (`SystemClass.java:15-17`)

### 11.3 `getMaxOperations() → integer`
The current operation budget: 20 000 000 by default, in a fight `cores × 1 000 000`
(`gen:fight/entity/EntityAI.java:405`). (`SystemClass.java:19-21`)

### 11.4 `getInstructionsCount() → integer`
Always `0` (legacy). (`SystemClass.java:31-33`)

### 11.5 `getUsedRAM() → integer`, `getMaxRAM() → integer`
RAM units × 8, in bytes. Used RAM counts live containers (base + per-element costs, see the
RAM section of the operations document) and compiled code; in Java it decreases only when the
host garbage collector frees objects, so the value is **not deterministic** in the reference.
Max RAM default 12 500 000 units (100 MB). (`SystemClass.java:23-29`, `AI.java:98,105,466-482`)

### 11.5b `getUsedDebug() → integer`, `getMaxDebug() → integer`
The size of the AI's log so far and its budget (oracle, upstream bcc97d9). Each entry counts
20 plus its text in UTF-16 units (a logged error or warning: its parameters and its stack
trace); `getMaxDebug()`
is 500 000. A console line that overflows the remaining budget is cut and ends with ` [...]`,
filling it exactly; later entries are dropped and `getUsedDebug() == getMaxDebug()`. Cost 1,
all versions; the `System.getUsedDebug()` / `System.getMaxDebug()` forms are v5 only (v2–4:
CLASS_STATIC_MEMBER_DOES_NOT_EXIST). A user function, variable or global with the same name takes priority. In a
fight the generator reports the budget of the farmer's log (shared by the farmer's entities).

### 11.6 `getDate() → string`, `getTime() → string`, `getTimestamp() → integer`
Formatted from the AI's clock date: in a fight, the moment the fight state was created (constant
during the fight, `gen:state/State.java:186,1853`); otherwise the current time. `getDate` →
`dd/MM/yyyy`, `getTime` → `HH:mm:ss` (24-hour), both in the host JVM's default time zone
(**Open:** production time zone, presumably Europe/Paris); `getTimestamp` → Unix seconds
(milliseconds / 1000). (`SystemClass.java:63-75`)

### 11.7 `getSourceLine() → integer`, `getSourceFile() → string`
Called directly, they are replaced at compile time by the line number (1-based, the line where
the call's name token is) / the absolute path of the file containing the call (always starting
with `/`). Used as a function value, they look up the calling LeekScript position at run time
(line 0 / `""` if none) (`SystemClass.java:82-102`, `test:TestSystem.java:25-63`).

### 11.8 `fileRead(path) → string`
A **string literal** path is resolved by the compiler like an include (relative to the calling
file) and the file's raw text embedded, which the call returns unchanged; a missing file is
`FILE_NOT_FOUND`, an oversized one `FILE_TOO_LARGE` (compile errors) (`SystemClass.java:105-107`,
`test:TestJSON.java:136-140`). Using `fileRead` as a value, or a path whose type cannot be a
string (`fileRead(12)`), is `FILE_PATH_EXPECTED`. No version gate is registered.

A path computed at run time (LeekScript `bcc97d9`, oracle) is the value's string form, looked up
relative to the calling file among the owner's files: a new path costs 1 000 operations, then
the file's length; a path already read is free (cached, failures included). A missing file logs
the warning FILE_NOT_FOUND(path) once and yields null (the string `"null"` in v1–3); over 64 KB
for a file or 256 KB in all, FILE_TOO_LARGE likewise. After 100 different paths, one console
warning ("fileRead / getLoadout : plus de 100 fichiers différents demandés pendant le combat,
les suivants sont refusés") and null for the following ones. Host functions with a file argument
(`getLoadout`) read the same way. A snippet has no files (every computed path is missing).

## 12. Colour functions (`standardClass` "Color")

`LeekFunctions.java:401-405`, `classes/ColorClass.java`. Free form in every version (no v5
namespace). Arguments are *to-integer*.
* `getColor(r, g, b) → integer`: `((r & 255) << 16) | ((g & 255) << 8) | (b & 255)` — each
  component is masked, not clamped (`getColor(256, 0, 0)` = 0).
* `color(r, g, b)`: identical, **v1–3 only** (replacement `getColor`).
* `getRed(c)` = `(c >> 16) & 255`, `getGreen(c)` = `(c >> 8) & 255`, `getBlue(c)` = `c & 255`
  (arithmetic shift on the 64-bit value).
Constants: `COLOR_RED` 0xFF0000, `COLOR_GREEN` 0x00FF00, `COLOR_BLUE` 0x0000FF; v5 only (the names
are free before): `COLOR_BLACK` 0x000000, `COLOR_WHITE` 0xFFFFFF, `COLOR_GRAY` 0x808080,
`COLOR_YELLOW` 0xFFFF00, `COLOR_CYAN` 0x00FFFF, `COLOR_MAGENTA` 0xFF00FF, `COLOR_ORANGE` 0xFFA500,
`COLOR_PURPLE` 0x800080, `COLOR_PINK` 0xFFC0CB, `COLOR_BROWN` 0xA52A2A.

## 13. Test framework asserts (v5 only)

`LeekFunctions.java:411-416,469-478`, `classes/TestClass.java`. Each takes an optional trailing
`message` (any) and returns a boolean verdict; none stops execution. Outside a test run a
failed assert writes `Assertion failed[: message][ (expected X, got Y)]` as an ERROR console
line and returns false; inside a test run the verdict is recorded by the test runner.
* `assert(condition[, message])`: passes iff `condition` is truthy.
* `assertEquals(expected, actual[, message])`: passes iff the test runner's "same value" check
  holds (**Open:** `TestRecorder.same` semantics, not read); failure messages use the *export*
  rendering.
* `assertNear(expected, actual, delta[, message])`: all three must be numbers and
  `|expected − actual| ≤ delta` (in double precision).
* `assertError(f[, message])`: `f` must be a function (otherwise fails with "expected a
  function"); passes iff calling `f()` raises a run-time error or logs one. Out-of-budget errors
  (operations, memory) and entity death are re-raised. Outside a test run nothing is caught.
* `fail([message])`: always fails.

## 14. Built-in classes, constants and reflection

### 14.1 Built-in classes (v2+ value of `x.class`, v3+ names usable in code)
`AI.java:379-412,4379-4399`. Hierarchy: `Value` ← {`Null`, `Boolean`, `Number`, `Array`,
`Map`, `Interval`, `Set`, `String`, `Object`, `Function`, `Class`}; `Number` ← `Real` ←
`Integer`; `Number` ← `BigInteger`; `JSON`, `System`, `Math` (v5) are standalone. `classOf`
maps integer → `Integer`, big integer → `BigInteger`, real → `Real`, null → `Null`, legacy and
v4 arrays → `Array`, functions → `Function`, classes → `Class`, objects → their class.
`instanceof` follows the hierarchy (an integer is an instance of `Real` and `Number`).
* Static fields: `Integer.MIN_VALUE` = −2^63, `Integer.MAX_VALUE` = 2^63 − 1 (64-bit in every
  version), `Real.MIN_VALUE` = 4.9E-324 (smallest positive subnormal), `Real.MAX_VALUE` =
  1.7976931348623157E308; v5 `Math.PI`, `Math.E`, `Math.Infinity` (final). (`AI.java:401-408`)
* Calling a built-in class as a constructor (`new Array()`, `Integer()`…)
  (`ClassLeekValue.java:562-584`): `Null` → null, `Boolean` → false, `Integer` → 0,
  `Real`/`Number` → 0.0, `String` → `""`, `Array` → empty array (legacy in v1–3), `Map` → empty
  map, `Set` → empty set, `Object` → empty object; `Value`, `JSON`, `System`, `Function`,
  `Class`, `Interval` → logs `UNKNOWN_CONSTRUCTOR` and returns null.
* v5 `new Array(n)` / `new Array(n, v)` (LeekScript `7872cfc`, `6b920ba`, `32ed440`, oracle): an
  array of `n` copies of `v` (null without `v`), built as `fill` does (cost `n`, operations §2);
  `n` is converted as `longint` (a real is truncated; booleans, strings and containers convert),
  a null size is the fatal `IMPOSSIBLE_CAST` `[null, integer]`, a negative one gives `[]`, beyond
  2³¹ − 1 it is `OUT_OF_MEMORY`. Typed `Array<T?>`-like: `Array<type of v>` (`Array<null>` without
  `v`). Stored into a typed slot (declaration, assignment, argument, return, element of a typed
  literal) the value `v` is converted to the element type (`integer`/`real` converted and null
  refused, `big_integer` converted, other non-null types refuse null; nullable elements are kept);
  the array's content is not checked otherwise. A size that cannot be an integer is
  `WRONG_ARGUMENT_TYPE` `[1, text, type, integer]` (E strict / W); in strict mode a narrowing size
  (`real`) warns `DANGEROUS_CONVERSION` `[(real), (integer)]`. The same through a class value
  (`var C = Array; new C(3)`). In v1–4, with more than two arguments, and for every other built-in
  class called with arguments: `UNKNOWN_CONSTRUCTOR` (E) plus `INCOMPATIBLE_TYPE` `[(argument
  types), ()]` (E strict / W).
* Reflection fields on any class value (`ClassLeekValue.java:320-343`): `name` (string),
  `super` (parent class or null), `fields`, `staticFields`, `methods`, `staticMethods` (arrays of
  names, legacy arrays in v1–3); then static fields, then generic/static method values, then the
  parent's. `x.class` on any value returns its class (`AI.java:2403-2406`).

### 14.2 Constants (`runner/LeekConstants.java`)
| Name | Value | Notes |
|---|---|---|
| `PI` | 3.141592653589793 | |
| `E` | 2.718281828459045 | |
| `Infinity` | +∞ (real) | |
| `NaN` | NaN (real) | no `Math.NaN` in v5 |
| `SORT_ASC`, `SORT_DESC` | 0, 1 | |
| `COLOR_RED/GREEN/BLUE` | 0xFF0000, 0x00FF00, 0x0000FF | |
| `TYPE_NULL` … `TYPE_INTERVAL` | 0 … 10 | §2.3 |
| `INSTRUCTIONS_LIMIT` | 300 000 | deprecated, informational |
| `OPERATIONS_LIMIT` | 20 000 000 | deprecated, informational (not the fight budget) |
| `CELL_EMPTY`, `CELL_PLAYER`, `CELL_OBSTACLE` | 0, 1, 2 | fight-oriented; the official list deprecates `CELL_PLAYER` for `CELL_ENTITY` (generator constant) |
All other official constants come from the fight generator (`gen:FightConstants.java`).

## 15. v5 method / namespace name table

Method-only aliases (v5), from the registry (`LeekFunctions.java:178-390`). Functions not listed
keep their registry name as method name (e.g. `a.push(x)`, `a.sort()`, `s.length()`,
`x.abs()`).

| Free function | v5 form |
|---|---|
| arrayRemoveAll, arrayMin, arrayMax, arraySlice, arrayMap, arrayFilter, arrayFind, arrayFlatten, arrayFoldLeft, arrayFoldRight, arrayPartition, arrayIter, arrayConcat, arraySort, arraySome, arrayEvery, arrayGet, arrayRandom, arrayFrequencies, arrayChunk, arrayUnique, arrayRotate, arrayClear, arrayToSet | `a.removeAll`, `min`, `max`, `slice`, `map`, `filter`, `find`, `flatten`, `foldLeft`, `foldRight`, `partition`, `iter`, `concat`, `sorted`, `some`, `every`, `get`, `random`, `frequencies`, `chunk`, `unique`, `rotate`, `clear`, `toSet` |
| mapSize, mapIsEmpty, mapClear, mapGet, mapValues, mapKeys, mapKeySet, mapIter, mapMap, mapSum, mapAverage, mapMin, mapMax, mapSearch, mapContains, mapContainsKey, mapRemove, mapRemoveAll, mapReplace, mapReplaceAll, mapFill, mapEvery, mapSome, mapFold, mapFilter, mapMerge, mapPut, mapPutAll | `m.size`, `isEmpty`, `clear`, `get`, `values`, `keys`, `keySet`, `iter`, `map`, `sum`, `average`, `min`, `max`, `search`, `contains`, `containsKey`, `remove`, `removeAll`, `replace`, `replaceAll`, `fill`, `every`, `some`, `fold`, `filter`, `merge`, `put`, `putAll` |
| setPut … setToMap | `s.put`, `putAll`, `remove`, `clear`, `contains`, `size`, `isEmpty`, `isSubsetOf`, `union`, `intersection`, `difference`, `disjunction`, `filter`, `toArray`, `sum`, `average`, `min`, `max`, `every`, `some`, `fold`, `iter`, `toMap` |
| intervalMin … intervalToSet (not intervalSize) | `i.min`, `max`, `isEmpty`, `isBounded`, `isRightBounded`, `isLeftBounded`, `isClosed`, `isRightClosed`, `isLeftClosed`, `contains`, `average`, `intersection`, `combine`, `toArray`, `toSet` |
| jsonEncode, jsonDecode | `JSON.encode`, `JSON.decode` |
| pre-v4 Number functions | `Math.f` / `Number.f` / `x.f()` |
| fromCodePoint | `String.fromCodePoint` |

Behaviour is identical to the free function except the v5 differences already noted:
`split` default limit −1, `mapPut` returns the previous value, null numeric arguments (§1.5).

## Appendix A — coverage of the official non-fight list

Every function of categories 1 (Math), 2 (String), 3 (Array), 4 (Map), 12 (Color), 13 (Set),
14 (Interval) and the language part of 10 (Util) in `get-all.json` is specified above:
abs acos asin atan atan2 binString bitCount bitLength bitReverse bitsToReal byteReverse cbrt
ceil cos exp floor hexString hypot isFinite isInfinite isNaN isPermutation leadingZeros log
log10 log2 max min number pow rand randFloat randInt randReal realBits rotateLeft rotateRight
round setBit signum sin sqrt tan testBit toDegrees toFixed toRadians trailingZeros ·
charAt codePointAt contains endsWith fromCodePoint indexOf length replace split startsWith
string substring toLower toUpper · arrayChunk arrayClear arrayConcat arrayEvery arrayFilter
arrayFind arrayFlatten arrayFoldLeft arrayFoldRight arrayFrequencies arrayGet arrayIter arrayMap
arrayMax arrayMin arrayPartition arrayRandom arrayRemoveAll arrayRotate arraySlice arraySome
arraySort arrayToSet arrayUnique assocSort average count fill inArray insert isEmpty join
keySort pop push pushAll remove removeElement removeKey reverse search shift shuffle sort
subArray sum unshift · mapAverage mapClear mapContains mapContainsKey mapEvery mapFill
mapFilter mapFold mapGet mapIsEmpty mapIter mapKeySet mapKeys mapMap mapMax mapMerge mapMin
mapPut mapPutAll mapRemove mapRemoveAll mapReplace mapReplaceAll mapSearch mapSize mapSome
mapSum mapValues · getBlue getColor getGreen getRed · setClear setContains setDifference
setDisjunction setFilter setIntersection setIsEmpty setIsSubsetOf setPut setPutAll setRemove
setSize setToArray setUnion · intervalAverage intervalCombine intervalContains
intervalIntersection intervalIsBounded intervalIsClosed intervalIsEmpty intervalIsLeftBounded
intervalIsLeftClosed intervalIsRightBounded intervalIsRightClosed intervalMax intervalMin
intervalSize intervalToArray intervalToSet · clone debug debugC debugE debugW fileRead getDate
getInstructionsCount getMaxDebug getMaxOperations getMaxRAM getOperations getSourceFile getSourceLine
getTime getTimestamp getUsedDebug getUsedRAM jsonDecode jsonEncode typeOf.

Registered but absent from the official list (also specified): `trim`, `unknown`, `color`,
`assocReverse`, the v5 set helpers (`setSum setAverage setMin setMax setEvery setSome setFold
setIter setToMap`) and the v5 asserts (`assert assertEquals assertNear assertError fail`).

Deprecated in the official list: `randFloat` (→ `randReal`), `subArray` (→ `arraySlice`),
`removeKey` (→ `mapRemove`), `assocSort`, `keySort` (no replacement); constants
`INSTRUCTIONS_LIMIT`, `OPERATIONS_LIMIT`, `CELL_PLAYER` (→ `CELL_ENTITY`).

## Appendix B — fight / generator functions (out of scope)

These names are registered by the fight generator (`gen:FightFunctions.java`, plugged in via
`LeekFunctions.setExtraFunctions`), not by the language runtime; they belong to the fight
generator specification. Category numbers are those of `get-all.json`.

* **Util (category 10, generator part):** clearMarks, deleteRegister, getLoadout, getRegister,
  getRegisters, mark, markText, pause, sendNotification, setRegister, show. `include` is a
  language construct (removed in v5 in favour of modules), not a library function.
* **Entity (5):** getAIID getAIName getAIPath getAbsoluteShield getAgility getAwakeningZone
  getBirthTurn getBulbType getCell getChestType getChips getComponents getCompositionName
  getCores getDamageReturn getEffects getEntity getEntityTurnOrder getFarmerCountry getFarmerID
  getFarmerName getForce getFrequency getItemUses getLaunchedEffects getLeek getLeekID getLevel
  getLife getMP getMagic getMobType getName getPassiveEffects getPlantTrigger getPlantTriggers
  getPlantType getPower getRAM getRelativeShield getResistance getScience getSide getStat
  getStates getStats getStrength getSummoner getSummons getTP getTeamID getTeamName getTotalLife
  getTotalMP getTotalTP getType getWeapon getWeapons getWisdom isAlive isAlly isDead isEnemy
  isStatic isSummon listen say setWeapon.
* **Weapon (6):** canUseWeapon canUseWeaponOnCell getAllWeapons getWeaponArea getWeaponCost
  getWeaponEffectiveArea getWeaponEffects getWeaponFailure getWeaponLaunchType
  getWeaponMaxRange getWeaponMaxScope getWeaponMaxUses getWeaponMinRange getWeaponMinScope
  getWeaponName getWeaponPassiveEffects isInlineWeapon isWeapon useWeapon useWeaponOnCell
  weaponNeedLos.
* **Chip (7):** canUseChip canUseChipOnCell chipNeedLos getAllChips getChipArea getChipCooldown
  getChipCost getChipEffectiveArea getChipEffects getChipFailure getChipLaunchType
  getChipMaxRange getChipMaxScope getChipMaxUses getChipMinRange getChipMinScope getChipName
  getCooldown isChip isInlineChip resurrect summon useChip useChipOnCell.
* **Field / map (8):** getCellContent getCellDistance getCellFromXY getCellX getCellY
  getDistance getEntityOnCell getLeekOnCell getMapType getObstacles getPath getPathLength
  isEmptyCell isEntity isLeek isObstacle isOnSameLine.
* **Fight (9):** getAliveAllies getAliveAlliesCount getAliveEnemies getAliveEnemiesCount
  getAllEffects getAlliedTurret getAllies getAlliesCount getAlliesLife getBulbCharacteristics
  getBulbChips getBulbStats getCellToUseChip getCellToUseChipOnCell getCellToUseWeapon
  getCellToUseWeaponOnCell getCellsToUseChip getCellsToUseChipOnCell getCellsToUseWeapon
  getCellsToUseWeaponOnCell getChipTargets getCurrentLoadout getDeadAllies getDeadAlliesCount
  getDeadEnemies getDeadEnemiesCount getEnemies getEnemiesCount getEnemiesLife getEnemyTurret
  getFarthestAlly getFarthestEnemy getFightBoss getFightContext getFightID getFightType
  getInventory getNearestAlly getNearestAllyTo getNearestAllyToCell getNearestEnemy
  getNearestEnemyTo getNearestEnemyToCell getNextPlayer getPreviousPlayer getTurn
  getWeaponTargets getWinner isBatchFight lineOfSight moveAwayFrom moveAwayFromCell
  moveAwayFromCells moveAwayFromEntities moveAwayFromLeeks moveAwayFromLine moveToward
  moveTowardCell moveTowardCells moveTowardEntities moveTowardLeeks moveTowardLine setLoadout.
* **Network (11):** getMessageAuthor getMessageParams getMessageType getMessages sendAll sendTo.

## Appendix C — open points (summary)

1. Transcendental math bit-exactness vs HotSpot intrinsics (§3).
2. v1 real formatting (`DecimalFormat`, locale, grouping) (§1.10).
3. v1–v2 behaviour on wrong argument counts (§1.1).
4. Null passed to set/interval/boolean parameters (host null dereference) (§1.3).
5. `setBit` overload chosen for a dynamically-typed third argument (§3.11).
6. `arrayToSet` in v1–3 (no legacy implementation) (§5.40).
7. JSON: non-finite reals, sets/integer intervals/functions/classes, private fields of class
   instances, empty input and trailing content in `jsonDecode` (§10).
8. `toLower`/`toUpper` locale; `getDate`/`getTime` time zone (§4.8, §11.6).
9. `assertEquals` equality (`TestRecorder.same`) (§13).
10. RAM-dependent results (`getUsedRAM`, exact `OUT_OF_MEMORY` point) are GC-dependent in Java;
    a deterministic policy must be chosen (§11.5).
11. NaN / −0.0 as map keys / set elements (§1.8).
