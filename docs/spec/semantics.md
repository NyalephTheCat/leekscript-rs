# LeekScript runtime semantics (language version 4)

Clean-room description of what a LeekScript program *does* at run time, written from a reading of the
official Java implementation (compiler that emits Java + runtime library). It is meant to be precise
enough for a bit-exact reimplementation. Nothing here is copied code; formulas and pseudo-code are
paraphrases.

## 0. Conventions

* **Scope.** Language version 4 (the default and highest public version), non-strict unless said
  otherwise. Behaviour that the *same* runtime gates on the version number is noted as
  "v1–3:" / "v5:". Syntax, static typing rules and operation (ops) accounting are only mentioned
  where they change observable values; they belong to other spec files.
* **Citations.** `File.java:line` refers to the reference sources. Unless prefixed, paths are under
  `src/main/java/leekscript/`; the most cited files are `runner/AI.java` (cited as `AI.java`),
  `runner/values/*.java` (`ArrayLeekValue.java`, `MapLeekValue.java`, …), `runner/LeekOperations.java`,
  `runner/LeekValueManager.java`, `runner/LeekValueComparator.java`, `runner/classes/*.java`,
  `compiler/JavaWriter.java`, `compiler/expression/*.java`, `compiler/bloc/*.java`,
  `compiler/instruction/*.java`. `test:X.java:n` = `src/test/java/test/X.java`. `gen:X.java:n` = the
  fight generator (`leek-wars-generator/src/main/java/com/leekwars/generator/...`), which hosts the
  runtime during fights.
* **Notation.** `i64` = Java `long` (two's complement, wrapping), `f64` = Java `double` (IEEE 754
  binary64), `i32` = Java `int`. "trunc(x)" = Java `(long) x` for a double (NaN → 0, toward zero,
  saturating at the i64 bounds). "trunc32(x)" = Java `(int) x` (for a double: NaN → 0, saturating at
  the i32 bounds; for a long: keep the low 32 bits). "log E(args)" = a *logged* (non-fatal) runtime
  error, see §8. "throw E" = a *fatal* runtime error.
* **Open:** marks behaviour that is ambiguous, untested, environment-dependent, or that looks like an
  accident the reimplementation must decide on.

---

## 1. Execution model in one page

1. An AI is compiled once. Its **main block** (top-level statements) is executed once per fight turn;
   top-level `var` declarations are ordinary locals of that execution and are re-initialised each
   turn (`MainLeekBlock.java:1079`).
2. **Globals** (`global g = e`) are fields of the AI object: they hold the default value of their
   declared type (null for untyped) until the declaration statement is executed for the first time,
   which evaluates `e` and sets an "initialised" flag; later executions of the statement do not
   re-evaluate `e` (`LeekGlobalDeclarationInstruction.java:writeJavaCode`, `MainLeekBlock.java:1050-1064`).
   Reading a global before its declaration ran yields that default (`test:TestGlobals.java:47-48`).
3. **Functions** are hoisted (callable anywhere) and **classes** are defined when the AI object is
   built (`MainLeekBlock.java:1017-1020`). Class **static fields** are initialised once, in
   `staticInit`, before the first turn (§6.9). In fights `staticInit` runs inside the first turn,
   after the ops counter reset, so it consumes that turn's budget (`gen:EntityAI.java:521-531`).
4. Values are dynamically typed. Optional type annotations are *not* erased: storing into a typed
   slot converts the value (§3.7), and statically typed numeric operands are compiled to native
   64-bit arithmetic — with results identical to the dynamic helpers unless stated.
5. A runtime error is either **logged** (execution continues, the faulty expression usually yields
   null) or **fatal** (the rest of the turn is abandoned). See §8.
6. **Strict mode** is a per-file flag independent of the version. Its only runtime differences
   described here: out-of-range array writes are fatal (§7.1), and typed-container reads are cast.

---

## 2. Value model

### 2.1 Kinds of values

| Kind | Java carrier | Mutable | Equality used by `==` (v4) | Identity used by map keys / set elements |
|---|---|---|---|---|
| null | `null` | – | null only equals null | null is a valid key/element |
| boolean | `Boolean` | no | by value | by value |
| integer | `Long` (i64) | no | numeric | `Long.equals` (1 ≠ 1.0) |
| real | `Double` (f64) | no | numeric (`==` on doubles) | `Double.equals` (bitwise: NaN = NaN, 0.0 ≠ -0.0) |
| big_integer | `BigIntegerValue` (arbitrary precision) | no | numeric, exact vs integers | by value, but distinct from integer |
| string | `java.lang.String` (UTF-16) | no | by content | by content |
| array | `ArrayLeekValue` (dense list) | yes | element-wise (loose, §4.10) | identity |
| map | `MapLeekValue` (insertion-ordered hash map) | yes | entry-wise (loose values) | identity |
| set | `SetLeekValue` (insertion-ordered hash set) | yes | same size + Java containment | identity |
| interval | `IntegerIntervalLeekValue` / `RealIntervalLeekValue` | no | identity | identity |
| object | `ObjectLeekValue` (anonymous `{…}`, class `Object`) | yes | identity | identity |
| class instance | generated subclass of `NativeObjectLeekValue` | yes | identity | identity (hash = per-AI object id) |
| class | `ClassLeekValue` | static fields only | identity | identity |
| function | `FunctionLeekValue` | no | identity (bound methods: same receiver + name) | same |

Sources: `AI.java:1125-1273`, `ArrayLeekValue.java:1137-1145`, `MapLeekValue.java:620-628`,
`SetLeekValue.java:136-144`, `IntegerIntervalLeekValue.java:77-85`, `ObjectLeekValue.java:612`,
`AI.java:214-217`, `ClassLeekValue.java:232-243`, `BigIntegerValue.java:339-347`.

All mutable containers are **reference values** in v2+: assignment, argument passing, returning,
storing in a container and iterating never copy them (§2.10). Every container, object and interval
gets an id from a per-AI counter at creation (`AI.java:4482`); ids only serve as hash codes and never
influence iteration order.

### 2.2 integer

1. Signed 64-bit two's complement. `+ - *`, unary minus, `++`/`--` wrap silently (Java long
   arithmetic). `Integer.MIN_VALUE` = −2^63, `Integer.MAX_VALUE` = 2^63−1 (`AI.java:401-402`).
2. Integer literals that do not fit in i64 become reals (`test:TestNumber.java:416` —
   `9223372036854775808` evaluates to `9.223372036854776E18`).
3. Integer results of `**` go through f64 (§4.6); `\` and `%` by zero are fatal (§4.4, §4.5).

### 2.3 real

1. IEEE 754 binary64 with Java semantics (no fused operations, round-to-nearest-even).
2. `∞`, `Infinity`, `NaN`, `π`/`PI`, `E` are constants (`LeekConstants.java:11-12`).
   `Real.MIN_VALUE` = 4.9E-324 (smallest subnormal), `Real.MAX_VALUE` = 1.7976931348623157E308
   (`AI.java:403-404`).
3. `-0.0` exists and prints as `-0.0` (`test:TestNumber.java:436`); it is falsy and `== 0`.

### 2.4 big_integer (v4+)

1. Arbitrary-precision signed integer, immutable (`BigIntegerValue.java:24`). Literals use the `L`
   suffix. Size is capped at 2^20 bits: any operation whose result (or, for `*`, `**`, `<<`, the
   *predicted* result size) exceeds it throws OUT_OF_MEMORY before computing
   (`BigIntegerValue.java:41,388-393`), after the console warning line
   `[BigInteger] résultat trop grand : N bits (max 1048576)` (N = the predicted size: `a + b` bits
   for a product, `exponent × bits` for `**`, `bits + shift` for `<<`, `max(bits, min(n, 2^20) + 1)`
   for `setBit`, `(length − 2) × 3` for a decimal string, checked before parsing it).
2. Mixed arithmetic: if either operand of `+ - * %` (and of `\ & | ^ << >> >>>` when the static or
   dynamic type says big) is a big_integer, the other operand is converted (§2.4.3) and the result is
   a big_integer (`AI.java:1768-1770,1801-1819,1839-1843,1647-1683`). A compound `\= &= |= ^= <<=
   >>= >>>=` on a `big_integer?` slot holding null converts the null to a big integer first (a
   charged creation) only for a plain local, a global or an implicit `this` field (`f |= 5` in a
   method); a captured variable, a static field or `this.f` keep the dynamic path (oracle).
3. Conversion to big: real → exact integer part of its decimal value (`BigDecimal.valueOf(x)` then
   truncation; ±∞/NaN → trunc(x)); integer → exact; boolean → 0/1; string → parsed in base 10
   (invalid string → Java NumberFormatException, i.e. a fatal non-LeekScript error, **Open:**);
   null → 0 in operators (`AI.java:1637-1639`); anything else → 0 plus a plain log line
   (`BigIntegerValue.java:231-244`).
4. `%` is the remainder (sign of the dividend); `\` truncates toward zero; `>>>` is treated as `>>`;
   `**` with a negative exponent yields 0; exponent is converted with trunc32 after longint
   (`AI.java:1872-1880`). Shift counts are clamped to the i32 range (`AI.java:1625-1630`).
   Division/remainder by zero raises Java `ArithmeticException` (fatal, §8.4).
5. Conversion from big: to integer = low 64 bits (Java `longValue`, wrapping); to real =
   nearest double (`AI.java:1461-1462,1499-1500`).

### 2.5 boolean, null

`true`/`false`, `null`. Both are immutable and compared by value. See truthiness in §3.1.

### 2.6 string

1. Immutable sequence of UTF-16 code units. Length, indexing, slicing and ordering all work on code
   units (`StringClass.java:12-55`).
2. Strings produced by concatenation, `join`, `string`, JSON encoding are capped at 2^25 code units;
   exceeding it logs the warning line `Chaîne trop longue : plus de 33554432 caractères` and throws
   OUT_OF_MEMORY (`AI.java:100,688-693`). (Plain `+`
   does not check the cap itself.)

### 2.7 array (v4+)

Dense, 0-based, ordered list of arbitrary values; no holes, no non-integer keys. Indexing details in
§7.1.

### 2.8 map (v4+)

Hash map preserving **insertion order**; keys are any values compared with Java `equals`/`hashCode`
(table in §2.1). Re-assigning an existing key keeps its position. Details in §7.2.

### 2.9 set

Insertion-ordered hash set with the same element identity as map keys. Details in §7.3.

### 2.10 Reference semantics, `@`, copies

1. v2+: containers, objects, class instances, functions and classes are shared by reference;
   numbers, booleans, strings are immutable so the distinction is invisible. Example: a callee that
   pushes into an array argument mutates the caller's array (`test:TestFunction.java:285,299`).
2. Function parameters are fresh variables: assigning to a parameter never affects the caller's
   variable (`test:TestFunction.java:253`).
3. The prefix `@` (reference) is accepted with a deprecation warning and is a no-op on expressions
   in v2+ (`LeekExpression.java:1179-1183`, `test:TestReference.java:43-45`).
   Quirk: a *named* function parameter declared `@p` (and not captured by a closure) is initialised
   with a **shallow copy** of the argument in v2+ (`FunctionBlock.java:669-675`). **Open:** untested
   for containers; anonymous functions do not copy.
4. Explicit copies: `clone(v)` = `clone(v, 1)`; `clone(v, d)` (`LeekOperations.java:186-243`):
   * null, numbers, booleans, strings, intervals, functions, classes → returned as is;
   * d = 0 → returned as is;
   * array / map / set / anonymous object → new container of the same kind whose elements
     (values for maps, field values for objects) are the originals if d = 1, or `clone(elem, d-1)`
     otherwise (map *keys* are never cloned);
   * class instance → a new instance of the same class, each declared field copied the same way
     (`ClassDeclarationInstruction.java:832-847`).

### 2.11 Built-in class values and `typeOf`

1. `x.class` yields `classOf(x)` (`AI.java:2404-2406,4379-4402`): Null, Boolean, Integer, Real,
   BigInteger, Array, Map, Interval, Set, String, Function, Class, the user class of an instance, and
   `Object` for anonymous objects.
2. Built-in hierarchy (`AI.java:380-398`): Value ← {Null, Boolean, Number, Array, Map, Interval, Set,
   String, Object, Function, Class}; Number ← {Real, BigInteger}; Real ← Integer. JSON, System, Math
   have no parent. Hence `12 instanceof Real` and `5L instanceof Number` are true
   (`test:TestObject.java:1080`, `test:TestBigInt.java:146`).
3. User classes without `extends` have no parent class value. **Open:** `new A() instanceof Object`
   and `… instanceof Value` therefore look false; untested.
   A user class extending `Array` or `Map` (directly or through user parents) is not
   instantiable as such: `new A(…)` yields a plain empty array (legacy array in v1–3) or map,
   charged 1 like any construction; its fields and methods are unreachable (`new A() instanceof
   A` is false, `a.m()` logs UNKNOWN_FIELD) (oracle). Extending `Set` fails to compile in the
   reference (Java compilation error).
4. `typeOf(x)` returns (`ValueClass.java:typeOf`, `LeekValueManager.java:143-157`,
   `LeekConstants.java:28-38`): 0 null, 1 number (integer, real, big), 2 boolean, 3 string,
   4 array, 5 function, 6 class, 7 object (anonymous or instance), 8 map, 9 set, 10 interval.
   Note the check order makes a class value report 6 although classes are also functions.

---

## 3. Conversions

All implicit conversions go through a handful of runtime functions. Several of them charge
operations proportional to string length; those charges are part of the behaviour (they can trigger
TOO_MUCH_OPERATIONS) but are only mentioned here.

### 3.1 Truthiness — `bool(v)` (`AI.java:1329-1368`)

| v | result |
|---|---|
| boolean | itself |
| integer | v ≠ 0 |
| real | v ≠ 0.0 (so NaN is **true**, -0.0 is false) |
| big_integer | v ≠ 0 |
| string | false for `""`, `"0"`, `"false"`; true otherwise (`"0.0"`, `" "`, `"False"` are true) |
| array, map, set | size ≠ 0 |
| anonymous object | number of fields ≠ 0 (`{}` is false) |
| class instance | number of declared instance fields (whole hierarchy, any visibility) ≠ 0 — an instance of a field-less class is **false** |
| interval | not empty (§7.4) |
| function, class | true |
| null | false |

Used by `if`, `while`, `for` conditions, `!`, `&&`, `||`, `xor`, ternary `?:`, elvis `?:`, typed
`boolean` slots. When the compiler knows the operand is an integer it emits `v != 0` (same result)
(`JavaWriter.java:371-389`).

### 3.2 To integer — `longint(v)` (`AI.java:1456-1492`)

1. real → trunc(v). integer → v. big → low 64 bits. boolean → 0/1.
2. array, map, set, object, class instance → their size (field count for objects).
3. integer interval → `intervalSize` (to − from, see §7.4); real interval → trunc(size).
4. string: `"true"` → 1; `"false"` → 0; `""` → 0; otherwise charge `len` ops, then if the whole
   string is a Java `long` literal (§3.6 `isLong`) → its value, else → **its length**.
5. function → 0 (class values are functions too, so also 0). null → 0.

### 3.3 To real — `real(v)` (`AI.java:1494-1530`)

Same table as 3.2 but: integer → exact conversion to the nearest double; big → nearest double;
intervals → size as double; string → parsed with `Double.parseDouble` when `isReal` (§3.6) holds,
else its length (`"true"` → 1.0, `"false"`/`""` → 0.0).

### 3.4 To i32 — `integer(v)` (`AI.java:1385-1420`)

Used for array *write* indices, slice bounds, string slices and the comparator result. Same as 3.2
except: real → trunc32; integer → **low 32 bits** (wraps!); big → not handled (Java
`RuntimeException("Valeur invalide")`, fatal UNKNOWN_ERROR — **Open:** e.g. `a[5L] = 1`); string uses
`isInt` (i32 range) and returns the length when not an i32 literal; function/class → 0; null → 0.

### 3.5 Other numeric views

* `number(v)` (internal, `AI.java:1422-1454`): numbers unchanged, boolean → 0/1, containers → size,
  string → real if `isReal`, else its length as integer, function/null → 0.
* The built-in `number(x)` *function* is different (`ValueClass.java:number`): a number is returned
  unchanged; a string containing `.` is parsed as real if `isReal`, a string without `.` is parsed
  as i64 if `isLong`; everything else (including `"1e3"`, `" 12"`, `true`) → 0
  (`test:TestNumberSyntax.java:58-74`).
* `signum`-like use (comparator results, `AI.java:1532-1538`): real → sign as −1/0/1 (NaN → 0),
  otherwise `integer(v)` (i32 truncation).

### 3.6 Number syntax predicates (`NumberSyntax.java`)

They answer exactly whether the corresponding Java parser would succeed:
* `isInt` / `isLong`: optional single `+`/`-`, then ≥ 1 digits, value within i32 / i64. "Digits"
  are any Unicode decimal digit (e.g. `"١٢"` and full-width digits are accepted). No spaces,
  underscores, exponent or radix prefix.
* `isReal`: leading/trailing characters ≤ U+0020 are ignored; optional sign; then `NaN`,
  `Infinity`, a decimal (`digits[.digits]` with at least one digit overall, optional `e`/`E`
  exponent with optional sign and ≥ 1 digit) or a hexadecimal float (`0x` mantissa with mandatory
  `p` exponent); optional final `f F d D`. ASCII digits only.

Consequences (`test:TestNumberSyntax.java:76-104`): `'abc' * 2` = 6, `'12' * 2` = 24,
`'1.5' * 2` = 6 (integer context uses `isLong`, so the length 3 is used), `5 / 'ab'` = 2.5,
`'10' / '4'` = 2.5, `'Infinity' - 1` = 7, `-'abc'` = −3, `'abc' < 2` is false, `'1' < 2` is true.

### 3.7 Conversions into typed slots

A typed variable declaration, typed parameter, typed field, typed global, typed return and `as`
convert the value with these rules (`JavaWriter.java:634-798`):

| target | source | conversion |
|---|---|---|
| integer | real | trunc |
| integer | big | low 64 bits |
| integer | anything else | `longint` (null → 0 in v1–4; v5: null throws IMPOSSIBLE_CAST) |
| real | integer | exact to double |
| real | anything else | `real` |
| boolean | non-boolean | `bool` |
| big_integer | anything | §2.4.3 |
| `integer?` / `real?` | any | null stays null, otherwise as above |
| Array / Map / Set (`T` or `T?`) | value of another kind | logs WRONG_ARGUMENT_TYPE (argument) or IMPOSSIBLE_CAST_VALUES (`as`) then fails with a Java ClassCastException (fatal, §8.4); `T?` lets null through (`AI.java:4289-4326`) |
| string, class, function, … | wrong kind | Java cast failure → fatal IMPOSSIBLE_CAST (e.g. `clone(<>) as Array`, `test:TestArray.java:735`) |
| any | – | no conversion |

Elements of a typed container (v5, oracle, a reference behaviour also present at `bcc97d9`): an
element slot typed `real` (not `real?`) converts an integer only when the stored value is
statically `integer` — `Array<real> a = [3]` and `a.push(3)` hold `3.0`, but `var x = 3`
`Array<real> a = [x]` or `a.push(x)` keep `3` — and never in a map or set literal or `put`; a read
`m[i]` of an element typed as a container fails with IMPOSSIBLE_CAST when the stored value is
another kind (stored through an untyped alias), null passing.

Untyped declarations without initialiser hold null; typed ones hold the type default: integer 0,
real 0.0, boolean false, string `""`, Array/Map/Set an empty container, big_integer 0
(`Type.java:24-31`, `ArrayType.java:32`, `MapType.java:31`, `SetType.java:69`,
`BigIntegerType.java:18`). Typed class fields differ (§6.8).

---

## 4. Operators

### 4.0 Lowering principle

Each operator has one dynamic helper (`add`, `sub`, `mul`, `div`, `intdiv`, `mod`, `pow`, `less`,
`equals_equals`, …) taking any values. When both operands are statically `integer`/`real`, the
compiler emits native Java arithmetic instead; Java's binary numeric promotion (long op double →
double) and long wrapping give the same results as the helpers. The specification below is the
helper's; where native code differs it is said.

Evaluation order is left operand, then right operand, for every binary operator (Java argument
order), except short-circuit operators.

### 4.1 `+` (`AI.java:1701-1775`, `LeekExpression.java:643-670`)

Apply the first matching rule:
1. Either operand is a string → `string(x) ++ string(y)` (§5; reals in Double.toString form,
   containers in their printed form, null → `"null"`).
2. x is an array: y array → new array = x's elements then y's; otherwise → copy of x with y
   appended. (`[1] + 1` = `[1, 1]`.)
3. x is a map and y is a map → new map: all entries of x, then entries of y whose key is absent
   from x (left side wins on conflicts) (`MapLeekValue.java:521-526`).
4. x is a set: y set → union (x's elements then y's new ones); otherwise copy of x plus y.
5. Either operand is big → big addition.
6. Either operand is a real → `real(x) + real(y)`.
7. Otherwise → `longint(x) + longint(y)` wrapping. So `1 + [1, 2]` = 3, `[1:2] + 1` = 2,
   `null + null` = 0, `true + true` = 2; a map plus a non-map non-string falls to rule 6 or 7
   (the map counts as its size).

### 4.2 `-` and `*` (`AI.java:1801-1819`)

1. Either operand big → big op.
2. Either operand real (runtime type `Double`) → `real(x) op real(y)`.
3. Otherwise → `longint(x) op longint(y)` wrapping. Strings in rule 3 use `isLong` or their length,
   containers their size. (`'1.5' - 0.5` = 1.0 by rule 2, `'1.5' * 2` = 6 by rule 3.)
4. Special case: two literal `null`s in `-` compile to the integer 0 (`LeekExpression.java:678`).

### 4.3 `/` (`AI.java:1830-1832`)

Always `real(x) / real(y)`, result real (v2+): `8 / 0` = ∞, `0 / 0` = NaN, `-8 / 0` = -∞,
`null / 5` = 0.0, `13 / true` = 13.0 (`test:TestNumber.java:771-802`). No error.
v1: division by a value whose real is 0 logs DIVISION_BY_ZERO and yields null (`AI.java:1821-1828`).

### 4.4 `\` integer division (`AI.java:1834-1837`, `LeekExpression.java:757-765`)

1. Big operand → big division (truncating).
2. Otherwise `longint(x) / longint(y)` with Java long division: truncation toward zero;
   `MIN \ -1` = MIN (no trap).
3. Divisor 0 (integer or big) → **fatal** error without parameters: DIVISION_BY_ZERO in v5,
   UNKNOWN_ERROR in v1–4 (LeekScript `bcc97d9`, `9889326`: existing AIs keep their behaviour). In
   v5 it is a Java exception: a call made by dynamic dispatch (`a.m()` on an untyped `a`) that
   raises it logs it and yields null (§6.5). There is no logged DIVISION_BY_ZERO in v2+.
4. The big form applies only when an operand is **statically** a big integer (§4.7 rule 3).

### 4.5 `%` (`AI.java:1839-1854`)

1. Big operand → big remainder (sign of the dividend).
2. Either operand real → Java `%` on doubles = C `fmod`: result has the sign of the dividend,
   `x % 0.0` = NaN, `x % ∞` = x, `∞ % y` = NaN.
3. Otherwise `longint(x) % longint(y)` (Java remainder: sign of dividend, `-7 % 3` = −1,
   `7 % -3` = 1, `MIN % -1` = 0). Divisor 0 → fatal DIVISION_BY_ZERO (v1: logs
   DIVISION_BY_ZERO, null).

### 4.6 `**` power (`AI.java:1856-1885`, `LeekExpression.java:766-782`)

1. Big operand: base converted to big, exponent `longint`; negative exponent → 0; else exact power;
   an exponent beyond the int range becomes the largest int of the same parity (`(-1L) ** 2³²` = 1,
   `0L ** 2³²` = 0, `2L ** 2³²` is OUT_OF_MEMORY).
2. Either operand real → `Math.pow(real(x), real(y))`.
3. Otherwise → `trunc(Math.pow((double) longint(x), (double) longint(y)))`; in v5 only, a result
   whose magnitude is between 2^53 and 2^63 is computed exactly when it fits in 64 bits
   (`3 ** 39` = 4052555153018976267 in v5, 4052555153018976256 in v1–4; LeekScript `bcc97d9`).
   Up to v4 a big-integer exponent beyond the int range is converted to int first
   (`2L ** 4294967296` = 1). Consequences: overflow **saturates** at
   ±(2^63−1)/−2^63 instead of wrapping (`2 ** 63` = 9223372036854775807); `2 ** -1` = 0; `0 ** 0` = 1; `(-8) ** (1/3)`-like cases follow
   Java `Math.pow` (NaN for negative base with non-integral exponent).
4. Literal special cases: `null ** null` compiles to 1, `null ** n` to `pow(0, n)`.
5. A `-` directly before a numeric literal is part of the literal, so `-2 ** 2` = 4 (syntax note).

### 4.7 Bitwise operators and shifts (`AI.java:1558-1590`, `LeekExpression.java:784-837`)

1. Operands converted with `longint`; 64-bit two's complement `&`, `|`, `^`, `~`.
2. `<<`, `>>` (arithmetic), `>>>` (logical) use Java long shifts: **only the low 6 bits of the
   count are used** (`1 << 64` = 1, `1 << -1` = MIN, `x >> 65` = `x >> 1`).
3. The big variants apply when an operand is **statically** a big integer (nullable included), and
   are decided at run time when an operand is statically a union of integers and big integers:
   `& | ^ ~` on infinite two's complement, `<<`/`>>` by the full (clamped) count, `>>>` = `>>`
   (`AI.java:1596-1683`). Any other static type (`any`, `var` locals, `any + 1L`, array elements…)
   takes the integer form even when the value is a big integer at run time: the value is read as its
   low 64 bits (`var x = 1L << 70; x >> 2` = 0) (oracle). Compound assignments (`x >>= 2`) on such a
   variable keep the run-time promotion.
4. Results of 1–2 are integers even for real operands (`5.9 & 3` = 1).

### 4.8 Unary operators

* `-x` (`AI.java:1544-1549`): integer → wrapping negation (`-MIN` = MIN); real → IEEE negation;
  big → exact; anything else → `-longint(x)` (so `-'5'` = −5, `-true` = −1, `-null` = 0).
* `!x` = `not bool(x)`; result boolean.
* `~x` = bitwise not of `longint(x)` (big: exact).
* `+x` does not exist as an operator (syntax).

### 4.9 Ordering comparisons `< <= > >=` (`AI.java:1279-1327`)

1. Both integers → i64 comparison.
2. Either is big: if both are "integer-like" (integer, big, boolean) → exact comparison; otherwise
   compare `real(x)` and `real(y)`. In v5 the library's orders (sort, min/max) compare an integer
   and a real exactly (`9007199254740993` after `9007199254740992.0`); up to v4 as doubles
   (LeekScript `bcc97d9`).
3. Both numbers → compare as doubles (an i64 beyond 2^53 is rounded first).
4. Otherwise → compare `real(x)` with `real(y)`. Consequently **strings compare by numeric value
   or by length**, not lexicographically: `"abc" < "abd"` is false (3 < 3), `"b" < "aa"` is true;
   arrays compare by size; null counts as 0; booleans as 0/1.
5. Any comparison involving NaN is false.

Result is a boolean. Statically numeric operands compile to Java comparisons with the same
results.

### 4.10 Equality

**v4 `==` and `!=`** (`LeekExpression.java:869-899,960-978`) — both are the *strict* equality
`equals_equals` and its negation. (v1–3: `==` was the loose `eq` below.) `===`/`!==` are the same
strict equality (with a deprecation warning in v4). Special cases:
* `x === null` (literal null on the right): `x is null`; if `x` is statically boolean/number the
  result is the constant false and `x` is **not evaluated** (`LeekExpression.java:841-847`).
  `x == null` goes through the general path (same result, `x` evaluated).
* Two statically-class-typed operands: reference identity.
* Two statically `integer` operands: i64 equality. Exception (v4 strict, LeekScript `61c1f5f`,
  oracle, TestFunction.java:274): when both operands of `==` are calls of array elements
  (`t[0](x) == t[1](x)`) typed `integer`, the reference compares the boxed results by reference,
  so the comparison is true only for equal values in −128…127 (the JVM's cache of small boxed
  integers): `200 == 200` is false there. Non-strict code, `!=` and v5 compare the values.

**Strict equality** `equals_equals(x, y)` (`AI.java:1252-1273`):
1. If either is null → both null.
2. Same primitive kind fast paths: integer/integer, string/string (content), boolean/boolean,
   real/real (IEEE `==`, so NaN ≠ NaN, 0.0 == -0.0).
3. Two anonymous objects, or any class instance on either side → identity.
4. Otherwise: the value kinds (`typeOf` numbering, §2.11) must be equal, then loose `eq(x, y)`.
   Integer, real and big share kind "number": `1 == 1.0` is true, `1 == 1L` is exact.

**Loose equality** `eq(x, y)` (`AI.java:1125-1246`) — used by v4 `==` on same-kind values, by
`switch`, and *element-wise inside container comparisons*:
1. integer/integer → i64 equality. x null → y is null.
2. big vs big/integer/boolean (either side) → exact integer equality.
3. x a number:
   * y number → doubles equal;
   * y boolean → `true` ⇔ x ≠ 0, `false` ⇔ x = 0;
   * y string → `"false"`, `"0"`, `""` ⇔ x = 0; `"true"` ⇔ x ≠ 0; `"1"` matches 1; else (after
     charging `len` ops) if x is a real: `isReal(y)` and x = parsed double; if x is an
     integer/big: `isInt(y)` (i32 range!) and x = parsed int;
   * y null → false; y anything else → x = real(y).
4. x a boolean: vs string → `"false"`, `"0"`, `""` mean false, any other string means true; vs number
   → x ⇔ (y ≠ 0); vs function → x; otherwise fall to step 9.
5. Arrays: same size and pairwise `eq` (`ArrayLeekValue.java:1117-1135`) — so in v4
   `[1] == [true]`, `[1] == ["1"]` and `[1] == [1.0]` are all **true**, while `1 == "1"` is false.
6. Maps: same size, and for each entry of x the key exists in y (Java key equality) and the values
   are `eq` (`MapLeekValue.java:596-618`).
7. Sets: same size and every element of x is *contained* (Java equality) in y
   (`SetLeekValue.java:117-134`); `<1> == <1.0>` is false.
8. x a function: vs boolean → y; otherwise identity (bound methods: same receiver and name).
9. x a string: vs string → content equality; vs number → mirror of step 3 (but always via
   `isReal`/`parseDouble`); vs boolean → mirror of step 4.
10. Otherwise Java `equals`: identity for intervals (`[1..2] == [1..2]` is false), objects, classes;
    content for strings; value for Boolean/Long/Double/big.

Cross-kind strict comparisons are always false in v4: `true == 1`, `false == ''`,
`true == [1]`, `12 == 'abc'` are false (`test:TestOperators.java:19-58`).

### 4.11 Logical and conditional operators

* `a && b`, `a || b`: short-circuit; operands tested with `bool`; **result is a boolean**, never
  an operand value (`LeekExpression.java:979-1016`).
* `a xor b` = `bool(a) != bool(b)`; both operands are always evaluated (`AI.java:4538`).
* `c ? a : b`: `bool(c)` selects; only the selected branch is evaluated.
* Elvis `a ?: b` (v4+): evaluate `a` once; if `bool(a)` → `a` (the value), else evaluate and return
  `b` (`LeekExpression.java:1855-1867`).
* `a ?? b`: evaluate `a` once; if it is not null → `a` (even `0`, `false`, `""`), else evaluate and
  return `b` (`LeekExpression.java:1017-1045`, `test:TestEdgeCases.java:309`).
* `x ??= v`: if the current value of `x` is not null, it is the result and `v` is **not evaluated**;
  otherwise `x = v` (`Box.java:258`, `AI.java:3629-3680`).

### 4.12 `in` / `not in` (`AI.java:4418-4444`)

`v in c` (with `not in` its negation):
* array → exists an element e with `equals_equals(v, e)` (strict, numbers by value: `1 in [1.0]` is
  true) (`ArrayLeekValue.java:531-568`);
* map → **key** membership with Java key equality (`1 in [1.0 : x]` is false);
* set → Java membership;
* integer interval → if v is an integer: exact bound test, else `real(v)` tested (with ±∞ matching
  an unbounded side); real interval → numeric test on `real(v)` (§7.4);
* anonymous object or class instance → v is a string naming a **public** field (methods do not
  count);
* anything else (strings included) → log OPERATOR_IN_ON_INVALID_CONTAINER(container), false.

### 4.13 `instanceof` (`AI.java:4404-4416`)

If the right operand is not a class value → log INSTANCEOF_MUST_BE_CLASS, false. Otherwise true iff
the class of the left value (§2.11) is that class or a descendant.

### 4.14 `as` and postfix `!`

`v as T` applies the typed-slot conversion of §3.7 for primitive targets; for class targets it is
a Java cast (fatal IMPOSSIBLE_CAST when incompatible). `v!` converts to the non-null version of its
static type; for `integer?`/`real?` a null raises a Java NullPointerException mapped to fatal
IMPOSSIBLE_CAST(`null`, type) (§8.4); for reference types no runtime check is made.

### 4.15 Increments and decrements

Target-dependent lowering (`LeekVariable.java:1746-1772,1577-1597`):
1. **Typed integer/real local, global or field**: native `++`/`--` (wrapping for integers).
2. **Untyped, non-captured local, untyped global or untyped field**: `x = add(x, 1)` (resp.
   `sub(x, 1)`); the value of a postfix form is `sub(new, 1)` (resp. `add(new, 1)`), computed again
   from the *new* value. Hence on non-numbers: `var s = "a"; s++` makes s = `"a1"` and the
   expression's value is `longint("a1") − 1` = 1; on null: x becomes 1, postfix value 0; on an
   array `[5]`: x becomes `[5, 1]`.
3. **Captured local (closure variable)** and **static field**: the box rules
   (`Box.java:83-170`): integer/real/big ±1; null → becomes ±1, postfix value 0; any other value →
   log INVALID_OPERATOR(`export(v) + "++"` or `"++" + export(v)`), result null, value unchanged.
4. **Array element** `a[i]++`: write-index rules of §7.1 (bad index → log ARRAY_OUT_OF_BOUND, null);
   the element becomes `add(old, 1)` / `sub(old, 1)`; postfix yields the old value
   (`ArrayLeekValue.java:226-260`).
5. **Map element** `m[k]++`: new value `add(get(k), 1)` stored (key created if absent); postfix
   yields the old value (null if absent), prefix the new one (`MapLeekValue.java:186-210`).
6. **Anonymous-object field**: missing field → **throw UNKNOWN_FIELD**; final → log
   CANNOT_ASSIGN_FINAL_FIELD, null; else box rules of 3 (`ObjectLeekValue.java:166-212`).
7. **Class-instance field through a dynamic receiver**: previous value read, `add/sub(prev, 1)`
   stored with the field's typed conversion; postfix yields prev (`AI.java:2565-2644`).
8. Other targets (e.g. `5[0]++`) → log VALUE_IS_NOT_AN_ARRAY, null.

### 4.16 Compound assignment

`x op= y` computes `x op y` with the binary rules above and stores it (with typed-slot conversion),
the expression's value being the stored value — with these exceptions:
1. **`+=` on containers** (`test:TestArray.java:13-35`): on a **non-captured local** (typed or not)
   it mutates in place (`add_eq`, `AI.java:1906-1920`): array += array → append all; array += v →
   push v; map += map → insert the absent keys; set += set → add all; set += v → add v; result is
   the same container. On **every other place** (captured local, global, instance field, static
   field, array element, map value, object field) v4 uses plain `+`, i.e. builds a **new**
   container; aliases keep the old one. v5: in place everywhere.
2. `/=` always stores a real; `\=` uses the integer division (big-aware).
3. `??=` see §4.11.
4. Element/field forms (`a[i] op= v`, `m[k] op= v`, `o.f op= v`) follow the write rules of §7 and
   §6.8: array index checked (log + null on failure, *the value expression is still evaluated*
   before the check), map key auto-created from null, missing anonymous-object field → throw
   UNKNOWN_FIELD.
5. Bit compound operators on array/map elements on failure yield 0 instead of null
   (`ArrayLeekValue.java:335-407`).

### 4.17 Assignment

`x = v` stores v (converted for typed slots) and yields the stored value. Exception: assigning to
an array element yields null when the index is invalid (non-strict v4) (§7.1).

---

## 5. Conversion to text

### 5.1 Three renderings

1. **`string(v)` (internal, `AI.java:2113-2131`)** — used by `+` concatenation, `debug*`, error
   parameters, `join`, string conversion of an object's field values: strings are returned **raw**.
2. **`export(v)` (`AI.java:2166-2240`)** — strings are wrapped in double quotes, *without* any
   escaping of inner quotes or control characters; everything else as `string`. Elements of arrays,
   maps (keys and values), sets and intervals are always rendered with `export`.
3. The built-in **`string(x)` function** (`ValueClass.java:string`): a string is returned unchanged;
   v4+ anything else is rendered with `export`; v1–3 with internal `string`.
   The only difference between `export` and internal `string` for non-strings is the rendering of
   **object and class-instance field values**: `export` quotes string fields, internal `string` does
   not. Example: `string({a: "x"})` = `{a: "x"}` but `"" + {a: "x"}` = `{a: x}`.
   `debug(v)` logs internal `string(v)`.

### 5.2 Scalars

* null → `null`; booleans → `true`/`false`.
* integer → Java `Long.toString`: optional `-` then decimal digits, no grouping.
* real (v2+) (`AI.java:2153-2164`): +∞ → `∞`, −∞ → `-∞`, NaN → `NaN`, otherwise **Java
  `Double.toString`** (JDK ≥ 19 semantics, the reference builds with Java 25):
  1. Zero → `0.0` or `-0.0`.
  2. Choose the decimal d: among all decimals that round (round-half-even) to the double, take those
     with the minimal number of significant digits m; **if m = 1, also admit 2-digit decimals**;
     pick the one closest to the exact value; on a tie, the one with an even last digit. (This is
     why `Real.MIN_VALUE` prints `4.9E-324`, not `5.0E-324`.)
  3. If 10^-3 ≤ |d| < 10^7: integer part (a single `0` if |d| < 1), `.`, then the fractional digits
     of d, at least one digit (`5.0`, `0.001`, `1234567.5`, `100.0`).
  4. Otherwise: scientific form `s.fffE±n` written as: one digit, `.`, the remaining significant
     digits (at least one, `0` if none), `E`, the exponent in decimal with `-` when negative and no
     `+` (`1.0E7`, `1.0E-4`, `9.223372036854776E18`, `-2.4414359423019505E-12`).
  Note: for many values a generic shortest-repr algorithm (Ryu/Grisu) gives the same digits, but the
  m = 1 rule and Java's formatting must be reproduced.
* v1 only: reals use `java.text.DecimalFormat` with the JVM default locale (tests show `0,5`, `-0`)
  (`AI.java:2159-2162`).
* big_integer (`BigIntegerValue.java:313-327`): no suffix. If its bit length ≤ 66 (the constant
  `20 / log10(2)` = 66.43…), the full decimal form. Otherwise an abbreviation:
  `digits = floor(bitLength × log10(2))`; `head` = decimal form of `v / 10^(digits − 10)` (integer
  division) cut to its first 10 characters (11 for negatives, the sign included); `tail` = `|v| mod
  10^10` zero-padded to 10 digits; result `head + "..." + tail`.

### 5.3 Containers

* **array** (`ArrayLeekValue.java:1092-1115`): `[` + elements joined by `, ` + `]`; empty → `[]`.
* **map** (`MapLeekValue.java:547-589`): empty → `[:]`; otherwise `[` + entries `k : v` (export of
  key, space-colon-space, export of value) joined by `, ` + `]`, in insertion order:
  `["a" : 12, "b" : 5]`.
* **set** (`SetLeekValue.java:146-177`): `<` + elements joined by `, ` + `>`; empty → `<>`.
* **interval**: integer interval (`IntegerIntervalLeekValue.java:93-111`): `[` if left-closed else
  `]`, then the lower bound (integer) or `-∞` if unbounded, `..`, the upper bound or `∞`, then `]`
  if right-closed else `[`. An empty integer interval is printed like any other (`[1..0]`). Real
  interval (`RealIntervalLeekValue.java:92-111`): empty → `[..]`; otherwise same brackets with both
  bounds printed as reals (`[1.0..2.0]`, `]-∞..5.0]`).

**Cycle / sharing detection.** One "visited" set (identity for containers) is created per top-level
rendering and **never shrinks**:
1. An array, set, anonymous object or class instance adds itself when rendering starts; a **map does
   not add itself**.
2. Before rendering an element/key/value/field: if it is in the visited set, emit `<...>`; otherwise,
   if it is a mutable container/object (arrays, maps, sets, objects, instances), add it, then render.
3. Consequences: a value shared twice inside one rendering prints `<...>` at its second occurrence
   even without a cycle (`[t, b]` with `t` and `b` the same array → `[[5], <...>]`,
   `test:TestReference.java:28`); a self-containing array prints `[<...>]`; a self-containing map
   prints one extra level: `[0 : [0 : <...>]]` (`test:TestMap.java:73,77`).

### 5.4 Objects, classes, functions

* **Anonymous object** (`ObjectLeekValue.java:502-545`): `{` + `name: value` joined by `, ` + `}`
  in field insertion order; `{}` when empty.
* **Class instance** (`AI.java:241-305`): if the class (or an ancestor) has a 0-argument method
  `string`, it is called; a string result is used verbatim (not quoted, even inside `export`); a
  non-string result logs STRING_METHOD_MUST_RETURN_STRING(class name) and falls back. Default form:
  `ClassName {f1: v1, f2: v2}` — fields of the root class first, then each subclass, in declaration
  order, all visibilities included; `ClassName {}` without fields.
* **Class value**: `<class Name>`.
* **Function value**: its name string — `#Anonymous Function` for lambdas, `#Function name` for
  named user functions and system functions (`#Function count`), `#Function Class.method` for
  method values (`FunctionLeekValue.java:296-303`, `FunctionBlock.java:865`,
  `test:TestFunction.java:434-440`).

---

## 6. Control flow, scoping, functions, classes

### 6.1 Scoping

* Lexical block scoping. Main-block locals are **not** visible inside functions
  (UNKNOWN_VARIABLE_OR_FUNCTION at compile time, `test:TestModules.java:37`); globals, functions
  and classes are visible everywhere. Name clashes are compile errors (v2–4).
* `return` from the main block ends the turn's execution; its value is the program result.
  A function without `return` (or with a bare `return`) returns the default value of its declared
  return type (null if untyped) (`FunctionBlock.java:722-724`). A returned value is converted
  to the declared return type, except in an anonymous function or lambda whose returns are all
  statically of that type: then none is (calling a typed function element, `t[0](c)`, returns
  its result as is; LeekScript `bcc97d9`, TestFunction.java:251).

### 6.2 Conditions and loops

1. `if`/`while`/`do…while`/`for` test their condition with `bool` (§3.1).
2. `for (init; cond; inc)` is a plain C-style loop; variables declared in `init` exist **once per
   loop**, not once per iteration (`ForBlock.java:writeJavaCode`).
3. `break`/`continue` act on the innermost loop (or `switch` for `break`).

### 6.3 `for (v in c)` and `for (k : v in c)` (`ForeachBlock.java:173-245`, `ForeachKeyBlock.java`)

1. `c` is evaluated once. If it is not an array, map, set or interval → log NOT_ITERABLE(c)
   (v2+) and skip the loop (`AI.java:2296-2302`).
2. The loop variables are declared once for the whole loop. If a closure captures one of them,
   all iterations share **one** cell, so closures created in different iterations observe the latest
   value. **Open:** behaviour asserted only indirectly (`test:TestLoops.java:399-411`).
3. **Array**: iteration by index: before each iteration test `i < current size`, then read element
   `i` (key = i). Size and content are re-read every time: elements pushed during the loop are
   visited, removals shift the following elements under the cursor, replacing the variable holding
   the array does not affect the loop (`AI.java:2334-2383`, `test:TestLoops.java:281-296`).
4. **Map**: insertion order, key = map key. **Set**: insertion order, key = 0, 1, 2, …
5. **Map/set modified structurally during iteration** (key added or removed; overwriting an existing
   key's value is not structural): Java's fail-fast iterator raises `ConcurrentModificationException`
   at the **next step** of the loop; in fights this is a fatal MODIFICATION_DURING_ITERATION
   (`gen:EntityAI.java:559-564`). A structural change during the **last** iteration is not detected
   (the iterator had already found there is no next element). **Open:** no test; this is plain
   `LinkedHashMap` iterator behaviour.
6. **Integer interval**: start at `from` (left-closed) or `from + 1` (left-open), step +1, continue
   while `x ≤ to` (right-closed) or `x < to`; key = 0, 1, … (`IntegerIntervalLeekValue.java:14-54`).
   An unbounded side means the loop only ends through ops exhaustion or `break`. **Real interval**:
   the same with reals: start `from` or `from + 1`, step 1.0 (so `]0.5..3]` yields 1.5, 2.5)
   (`RealIntervalLeekValue.java:14-54`).
7. Typed loop variables convert each element (`for (integer k : string x in …)`), wrong kinds are
   fatal IMPOSSIBLE_CAST (`test:TestLoops.java:301`).

### 6.4 `switch` (`SwitchBlock.java:185-508`)

1. The subject is evaluated once.
2. Cases are tested in source order; a case matches when `eq(subject, label)` (**loose equality**,
   §4.10) holds for one of its labels; labels are evaluated lazily in that order. The `default`
   clause is taken when nothing matches, wherever it is written.
3. From the selected clause, execution falls through the following clauses until `break`,
   `return`, `continue` (of an enclosing loop) or the end.
4. A null subject matches only `case null`.

### 6.5 Functions and calls

1. **Direct calls** to user functions are checked statically (arity). Parameters with defaults
   generate one entry per arity; default expressions are evaluated at call time, left to right, and
   may refer to earlier parameters (`FunctionBlock.java:640-726`).
2. Arguments are converted to typed parameter types (§3.7).
3. **Calls through a value** (`f(…)` where `f` is a variable, element, field…) go through
   `execute` (`AI.java:4243-4255`):
   * class value → construction (§6.8);
   * function value → called; a missing argument gets the parameter's default expression if it
     has one (named functions only) and otherwise the default value of the parameter's type (null
     when untyped); extra arguments are ignored. Arguments for typed parameters are Java-*cast*,
     not converted: a value of the wrong kind is a fatal IMPOSSIBLE_CAST
     (`FunctionBlock.java:862-878`, `AnonymousFunctionBlock.java:130-133`,
     `test:TestFunction.java:465`); **Open:** the exact cast rules for typed lambda parameters
     (e.g. an integer passed to a `real` parameter) were not traced;
   * anything else → log CAN_NOT_EXECUTE_VALUE(value), null.

   When the called value is statically typed as a function returning `integer`, `real` or
   `boolean` (`Function<integer => integer> f`; not a nullable return), the result is unboxed as
   Java does: `integer`/`real` take any number (a real is truncated for `integer`, an integer
   widened for `real`, a big integer converted) and anything else — null included — is the fatal
   IMPOSSIBLE_CAST(type, `java.lang.Number`); `boolean` requires a boolean, else
   IMPOSSIBLE_CAST(type, `boolean`) (`test:TestFunction.java:465`: a `void` function passed for a
   `Function<integer => integer>` fails when called, in every version).
4. `o["m"](args)` on an object/instance looks up a method by name and argument count, falling back
   to a field holding a function (`LeekValueManager.java:178-213`).
5. **Recursion** is native Java recursion. Exhausting the JVM thread stack raises
   `StackOverflowError` → STACKOVERFLOW, fatal (`gen:EntityAI.java:543-550`); when one of the calls
   on the stack is made by reflection (dynamic method dispatch on a receiver not statically a class
   instance, `o[k](…)` on an instance, a `string()` method called by a conversion) the JVM error
   escapes the handlers: fatal UNKNOWN_ERROR(`java.lang.StackOverflowError`) (oracle). The depth limit is
   **implementation-defined** (JVM stack size, frame sizes). **Open:** a reimplementation must pick a
   fixed depth.

### 6.6 Closures and captures (`LeekVariableDeclarationInstruction.java:writeJavaCode`)

1. A local or parameter referenced by an inner function is stored in a shared mutable cell ("box")
   created when its declaration executes. Closures capture the **cell**: reads see later writes from
   either side and writes from the closure are visible outside (`test:TestFunction.java:303-304`).
2. A declaration executed again (loop body) creates a new cell; a `for` init or `foreach` variable
   is one cell for the whole loop (§6.2, §6.3).
3. `var f = function() { … f … }`: the cell is created (null) before the function value is stored,
   so a lambda can call itself recursively.
4. Captured variables use the box rules for `++`/`--` (§4.15.3) and the copying `+=` (§4.16.1).

### 6.7 Globals and statics initialisation order

* Globals: §1.2. A global is a single slot shared by all turns.
* Static fields (`MainLeekBlock.java:1033-1047`, `ClassDeclarationInstruction.java:1253-1338`):
  phase 1, for every user class in declaration order, create every static field holding null — or
  directly its literal value for a `static final` field initialised by a compile-time literal;
  phase 2, for every class in the same order and each static field in declaration order, evaluate
  its initialiser and store it with typed conversion; typed numeric/boolean statics without
  initialiser get 0/0.0/false; other typed statics stay null in v1–4. A static initialiser reading a
  not-yet-initialised static (later field, later class) sees null. **Open:** the order of
  `mUserClassesList` was not verified for classes declared in included files.

### 6.8 Classes (v2+)

Instances are generated Java classes, one per user class, extending their parent's
(`ClassDeclarationInstruction.java:768-1121`).

**Construction** `new C(args)` (`ClassLeekValue.java:562-613`):
1. Charge 1 op; allocate the instance: parent classes first, each class initialises its own
   declared fields in declaration order — evaluating the initialiser expression **anew for every
   instance** (with typed conversion), or the default: untyped → null; integer/real/boolean → 0 /
   0.0 / false; other typed fields → null in v1–4 (v5: the local default). An instance field's
   initialiser is compiled outside the class's scope: `this` and the class's members by bare
   name — fields, statics, methods — are UNKNOWN_VARIABLE_OR_FUNCTION; globals and qualified
   statics (`C.S`) are fine. A static field's initialiser sees the statics by bare name (checked
   on the Java generator, v4 and v5, 2026-12-15).
2. Select the constructor: try arity `n = len(args)`, then `n−1`, … down to 0, using the first
   arity that exists (constructors are inherited; extra arguments are dropped). Every class has an
   implicit public 0-ary constructor if it declares none of arity 0.
3. Run it. In v1–4 a constructor of a class with a user parent **first calls the parent's 0-ary
   constructor**, then its own body; an explicit `super(…)` in the body runs the selected parent
   constructor again on the same object (so the parent constructor may run twice). v5 removes the
   implicit call when the body starts with `super(…)` (`ClassDeclarationInstruction.java:906-908`,
   `LeekFunctionCall.java:1420-1431`).
4. If no arity matches (only reachable dynamically), log UNKNOWN_CONSTRUCTOR(name, n) and return the
   allocated instance. A constructor body that raises a Java exception (a division by zero up to
   v4) logs it and the selection goes on with the next lower arity (LeekScript `bcc97d9`, oracle).
   A null argument for an `integer`, `real` or `boolean` parameter of the selected constructor
   matches nothing: UNKNOWN_CONSTRUCTOR(name, n) is logged and the instance keeps its field
   defaults (TestClass.java:800); a literal null passes a container parameter (:802).
5. Built-in class values construct defaults: `new Integer()` → 0, `new Real()`/`new Number()` → 0.0,
   `new String()` → `""`, `new Boolean()` → false, `new Null()` → null, `new Array()`/`Map`/`Set`/
   `Object` → empty; `Value`, `JSON`, `System`, `Function`, `Class`, `Interval` called as a class
   value log UNKNOWN_CONSTRUCTOR and yield null (`ClassLeekValue.java:562-577`).

**Methods.** Each method arity is a Java method; dispatch is Java virtual dispatch on
(name, arity), so subclass methods override parent methods of the same arity. `super.m(…)` calls the
parent's implementation statically. Inside methods `this` is the receiver. Static methods are
resolved on the class value.

**Dynamic member access** (receiver not statically known; `AI.java:2403-2435,2544-2563,4079-4192`):
1. `o.f` read: `f == "class"` → class value. Instance field: visibility checked against the calling
   class (private: only code of the declaring class; protected: the declaring class and its
   descendants; else public) — violation logs PRIVATE_FIELD/PROTECTED_FIELD(class, field) and yields
   null. No such field but a method `f` exists → a **bound method** value (`#Function C.f`) whose
   call dispatches on the call's argument count: exact arity, else the closest lower arity
   (truncating arguments), else the closest higher arity (padding with null); two bound methods are
   equal iff same receiver and name (`ClassLeekValue.java:204-243`). Otherwise log
   UNKNOWN_FIELD(object, field), null.
2. `o.f = v`: missing field → log UNKNOWN_FIELD, null; final field → log CANNOT_ASSIGN_FINAL_FIELD,
   null; private/protected violation → logged, null; otherwise store with the field's typed
   conversion; a non-convertible value logs IMPOSSIBLE_CAST and yields null (`AI.java:2461-2508`).
3. `o.m(args)`: a method with that name and exact argument count is called (visibility checked,
   PRIVATE_METHOD/PROTECTED_METHOD(receiver's class, m) logged); otherwise, if a field `m` exists, its value is executed;
   otherwise log UNKNOWN_FIELD(object, m), null. A v5 library method called on an untyped
   receiver is chosen by its arguments too: an `integer` parameter given anything but an
   integer or null finds no method (`s.charAt(1.5)`: UNKNOWN_FIELD, null; TestMethods.java:299).
   On an anonymous object a missing `m` logs
   UNKNOWN_METHOD(`Object`, `m(x, …)`) (one `x` per argument) instead (oracle). An error raised
   inside a method body propagates — except, when the receiver's static type is not exactly a
   user class (`var s`, a nullable or container-element receiver), an error the reference raises
   as a *Java exception* (a failed typed conversion: IMPOSSIBLE_CAST(from, to), or `?`, `?` after a
   failed container conversion; a null set/interval argument) is logged with its parameters and
   the call yields null (`AI.java:4079-4130`, oracle).
4. Statically typed receivers compile to direct Java field/method access: visibility is checked at
   compile time and a null receiver raises a Java NullPointerException → fatal UNKNOWN_FIELD /
   IMPOSSIBLE_CAST (`AI.java:948-972`).

**Anonymous objects** (`ObjectLeekValue.java`): fields are created on first assignment
(`o.x = 1` on `{}` adds `x`); reading a missing field logs UNKNOWN_FIELD(`Object`, name) and yields
null; compound assignment or `++` on a missing field **throws** UNKNOWN_FIELD; `o["x"]` reads field
`string("x")`. On a class instance, `o[k]` reads the field or method named `string(k)`; a name that
is neither (statics included) logs VALUE_IS_NOT_AN_ARRAY(o) and yields null in v3+ (v2: silent
null) (oracle).

**v5 visibility of reflective reads** (LeekScript `87f304f`): read from outside the class,
`C.fields`, `C.staticFields`, `C.methods`, `C.staticMethods` list the public members, plus the
protected ones from a descendant (a method name when one of its overloads is visible); an
instance's `keys()` lists its public fields only (even called from the class); `o["m"](args)`
checks the rights like `o.m(args)` (PRIVATE_METHOD/PROTECTED_METHOD(class, name) logged, null);
reading a method as a value (`o["m"]`, `o.m`, `C.m`) fails (logged, null) when no overload is
readable, and otherwise checks the overload chosen at each call (the error names the declaring
class and the overload `m_<arity>`). Until v4, brackets on a class value read with the class's own
rights (`A["s"]` reads a private static field).

**Fields masked by Java variables** (v2–4, LeekScript `bcc97d9`, oracle): the generated Java of a
method names a field `f` and a LeekScript local `x` both by their Java names (`u_x`), so in a
non-static method (and its anonymous functions and lambdas) a field named `u_<n>` is masked by
an in-scope local `<n>` (a parameter, a loop variable, a local of the enclosing method):
`this.u_x`, `u_x` and `this['u_x']` read the local (cost 1); `this.u_x = v`, `u_x = v`,
`u_x += v` and `u_x++` write it, while `this.u_x += v`, `this.u_x++` and `this['u_x'] = v` write
the field; `++this.u_x` is CANT_ASSIGN_VALUE. Inside an anonymous function or lambda the Java
parameters `ai`, `thiz` and `values` mask fields of those names: reading `ai` (or `this.ai`) is a
fatal UNKNOWN_ERROR except in a comparison (`ai == x` is false) and `typeOf(ai)` (0); `thiz` reads
null; `values` is UNKNOWN_ERROR. Writing a captured local through a mask, or `ai`, inside an
anonymous function does not compile (COMPILE_JAVA). Static methods and v5 are not affected.

**Class values**: `C.name`, `C.fields`, `C.staticFields`, `C.methods`, `C.staticMethods` (arrays of
names), `C.super` (parent class value or null), static fields (visibility-checked like instance
fields, with PRIVATE_STATIC_FIELD/PROTECTED_STATIC_FIELD), `C.m` = an unbound method value whose
first argument is the receiver, or a static method value (`ClassLeekValue.java:320-347`). Visibility
errors name the class **declaring** the field (`B.x` with `x` private in parent `A` logs
PRIVATE_STATIC_FIELD(`A`, `x`)). Writing a static field — plain, compound (`c.x += 1`) or `++`/`--`
— ignores visibility in v1–4 (the update reads the field without a check either); in v5 a violation
is checked once, logged, and the field is left unchanged (null result). An update of an instance
field (`o.f += 1`, `o.f++`) likewise checks visibility once (one log, field unchanged). Assigning a final static field through the dynamic path
throws CANNOT_ASSIGN_FINAL_FIELD.

---

## 7. Containers

### 7.1 Arrays

**Read `a[i]`** (`ArrayLeekValue.java:468-529`): `n = longint(i)`; if `n < 0` then `n += size`;
if still outside `[0, size)` → log ARRAY_OUT_OF_BOUND(n, size) and yield null; else the element.
So `a[-1]` is the last element, `a[1.7]` is `a[1]`, `a["2"]` is `a[2]`, `a[null]` is `a[0]`.

**Write `a[i] = v`** (non-strict, `ArrayLeekValue.java:204-210,500-508`): `n = integer(i)`
(**i32 truncation**: `a[4294967296] = x` writes index 0), negative indices from the end, out of
range → log ARRAY_OUT_OF_BOUND and the expression yields null; the array never grows by
assignment (`test:TestArray.java:340-361`). Strict mode: same index computation but out of range
**throws** ARRAY_OUT_OF_BOUND (`ArrayLeekValue.java:212-224`).

**Slices** `a[s:e:k]` (any of the three omissible; v4+) (`ArrayLeekValue.java:823-863`): returns a
new array.
1. `k = longint(k)`, absent → 1; `k == 0` → 1. Up to v4 `k` is then converted to int, and one
   that becomes 0 (2³²) is an UNKNOWN_ERROR (LeekScript `bcc97d9`).
2. Start: absent → 0 if k > 0 else size − 1; else `integer(s)`, plus size if negative, then clamped
   to ≥ 0 (k > 0) or ≤ size − 1 (k < 0).
3. End: absent → size if k > 0 else −1; else `integer(e)`, plus size if negative, then clamped to
   ≤ size (k > 0) or ≥ −1 (k < 0).
4. Take `start, start+k, …` while `< end` (k > 0) or `> end` (k < 0).
Strings use the same algorithm and return a string; intervals see §7.4; other values log
VALUE_IS_NOT_AN_ARRAY and yield null (`AI.java:3773-3933`).

**Mutation helpers** (stdlib, semantics only): `push` appends; `pop` removes the last element
(empty → log ARRAY_OUT_OF_BOUND(0, 0), null); `shift` removes the first; `unshift` inserts at 0;
`insert(a, v, p)`: negative p from the end, then Java insertion (p = size appends; outside
`[0, size]` → log ARRAY_OUT_OF_BOUND); `remove(a, i)` removes at i, no negative indexing (bad
index → log, null); `removeElement` removes the first Java-`equals` match (`1` does not match
`1.0`) (`ArrayLeekValue.java:577-730,1055-1072`). Searching helpers differ in equality:
`search`/`inArray`/`in` use strict `==`, `search(a, v, from)` and `removeAll` use Java `equals`.

### 7.2 Maps

1. Keys are used exactly as given; no numeric normalisation (`m[1]` and `m[1.0]` are different
   entries); a container used as key is keyed by identity.
2. Read `m[k]`: the value or null when absent; never an error in v1–4 (`MapLeekValue.java:140-143`).
3. Write `m[k] = v`: insert at the end if new, replace in place otherwise; yields v.
4. Iteration, printing, `mapKeys`/`mapValues`: insertion order.
5. Literals `[k1: v1, …]` evaluate keys and values left to right; syntactically identical constant
   keys are a compile error; equal keys computed at run time overwrite (first position kept).
6. `m1 + m2` and `m += m2`: left side wins (§4.1, §4.16).
7. `jsonEncode` sorts keys by their `string` form (`MapLeekValue.java:630-646`).

### 7.3 Sets

Literal `<a, b>` adds in order; `<a..b>` inside a set literal adds every integer from `longint(a)` to
`longint(b)` inclusive, ascending or descending (`AI.java:3948-3960`). Membership, `setPut`,
`setRemove`, union/intersection/difference use Java equality; results keep the left operand's order
then new elements.

### 7.4 Intervals

1. **Kind**: decided at compile time from the static bound types (`LeekInterval.java:74-148`): a
   real bound or two missing bounds → real interval; an integer bound (and no real) → integer
   interval; otherwise decided at run time — integer interval iff both bound *values* are integers
   (`AI.java:4266-4271`). `[..]` (both closed, no bounds) is the empty real interval `]0.0..0.0[`.
   Missing bounds are −∞/+∞ (for integer intervals: i64 MIN / MAX, which act as infinities).
2. Integer interval bounds go through `longint`, real ones through `real`. A closed infinite bound
   is a compile error, or at run time throws INTERVAL_INFINITE_CLOSED
   (`IntegerIntervalLeekValue.java:63-75`).
3. **Empty** iff `to < from`, or `from == to` with at least one open side (`[1..1]` is not empty).
4. **Size** (`intervalSize`, also the numeric value of an interval): empty → 0; unbounded → i64
   MAX (integer) / ∞ (real); else `to − from` (integer: MAX on overflow). So `[1..10] * 2` = 18
   (`test:TestInterval.java:101-117`).
5. **Membership** (`in`, `intervalContains`): `(closedLeft ? from ≤ x : from < x) and
   (closedRight ? x ≤ to : x < to)`, comparisons mixing i64 and f64 per Java promotion; for
   integer intervals an integer x equal to MIN/MAX matches an infinite side, and for both kinds ±∞
   matches an infinite side (`Infinity in [0..[` is true).
6. **Slicing** `i[s:e:k]` (`IntegerIntervalLeekValue.java:468-502`,
   `RealIntervalLeekValue.java:339-374`): empty interval → `[]`; real interval unbounded → log
   CANNOT_ITERATE_UNBOUNDED_INTERVAL, null; `step = real(k)` (0 → 1); `count = trunc32((to − from) /
   |step|) + 1` computed in 64 bits in v5 (the span `to − from` in the bounds' type); up to v4 the
   count and the positions are ints, so a count beyond 2^31 overflows and the slice is empty
   (`[1..5000000000][0:2]` = `[]`, LeekScript `bcc97d9`); s/e are positions in `0..count` (`longint`; negative counts from the end, then
   clamped); for
   step ≥ 0 element p is `from + p × step`, for step < 0 it is `to + p × step`; elements are **always
   reals** and the openness of the bounds is ignored (`[1..10][2:4:2]` = `[5.0, 7.0]`,
   `[1..3][::-1.5]` = `[3.0, 1.5]`). **Open:** integer intervals do not check boundedness here.
7. Intervals are immutable and compared by identity.

### 7.5 Sorting and ordering

1. Default sort order (`sort`, `arraySort`, `SORT_ASC`/`SORT_DESC`) (`ArrayLeekValue.java:36-91`):
   compare kinds first by `typeOf` number — **null < number < boolean < string < array < function <
   class < object < map < set < interval**; within a kind: booleans false < true; numbers exact for
   two integers or integer-likes with a big, else `Double.compare` (−0.0 < 0.0, NaN greatest, NaN
   equal to NaN); strings by UTF-16 code units (Java `compareTo`); arrays by size; everything else
   equal. DESC swaps the operands.
2. The algorithm is Java's `Collections.sort` = **TimSort, stable**. With a user comparator, the
   sequence of comparator calls (hence its side effects, ops and errors) is TimSort's and must be
   reproduced exactly. The comparator result is reduced with the signum rule of §3.5 (an integer
   result is first truncated to i32, so a difference ≥ 2^31 can flip sign). An inconsistent
   comparator can make TimSort throw "Comparison method violates its general contract!", fatal
   AI_INTERRUPTED in fights (`gen:EntityAI.java:589-598`).
3. `arrayMin`/`arrayMax`/`mapMin`/`setMax`… use a **different** order
   (`LeekValueComparator.java:80-119`): null < boolean < number < string < (v1–3 arrays by size);
   numbers compared as in 1; any other value on the left compares as "smaller" and on the right as
   "larger" than numbers/strings, so the result for mixed containers depends on element order.
4. Shuffling: §9.

---

## 8. Runtime errors

### 8.1 Logged errors (`AI.java:1062-1080`)

Logging an error:
1. charges **10 000 operations** with the checked counter — this can itself throw
   TOO_MUCH_OPERATIONS;
2. appends to the AI log an entry `[0, type, trace, errorCode, params]` where type 3 (error) is
   stored as 8, 2 (warning) as 7; `errorCode` is the ordinal in `common/Error.java`; `params` are the
   parameters converted with internal `string` (which may call user `string()` methods and costs
   ops); trace = one line `\t▶ AI <file>, line <n>\n` per LeekScript frame, innermost first, at most
   52 then `[...]` (`AI.java:771-794,872-879`, `BasicAILog.java:22-52`);
3. the log has a 500 000-character budget; once exhausted entries are silently dropped but the cost
   is still charged (`AILog.java:22`, `BasicAILog.java:24-27`);
4. execution continues; the operation that logged returns null (some bit/intdiv helpers on
   containers return 0).

### 8.2 Fatal errors

A fatal error stops the current execution (turn): the generator records an AI-error action, logs
the error, keeps the AI for the next turn with its globals intact (`gen:EntityAI.java:516-618`).

| Cause | Code (ordinal) | Notes |
|---|---|---|
| operation budget reached (`counter ≥ max` after a checked charge) | TOO_MUCH_OPERATIONS (101) | `AI.java:496-502` |
| RAM budget / string > 2^25 / big_integer > 2^20 bits | OUT_OF_MEMORY (103) | `AI.java:688-741` |
| integer `\` or `%` by zero, big division by zero | AI_INTERRUPTED (64), param = Java message (`/ by zero`, `BigInteger divide by zero`) | `gen:EntityAI.java:552-557` |
| map/set structurally modified during foreach | MODIFICATION_DURING_ITERATION (111) | `gen:EntityAI.java:559-564` |
| stack exhaustion | STACKOVERFLOW (76) | |
| inconsistent sort comparator | AI_INTERRUPTED (64) | |
| strict-mode out-of-range array write | ARRAY_OUT_OF_BOUND (96) | |
| missing field in `o.f op=` / `o.f++` on anonymous objects; static field compound op on unknown field | UNKNOWN_FIELD (72) | thrown, no params |
| compound op on a final static field | CANNOT_ASSIGN_FINAL_FIELD (107) | |
| closed infinite interval bound at run time | INTERVAL_INFINITE_CLOSED (142) | |
| failed typed conversion / cast, null where a primitive is required | IMPOSSIBLE_CAST (122) | from Java exceptions, §8.4 |
| v5: null → integer/real conversion, strict missing map key | IMPOSSIBLE_CAST, MAP_KEY_NOT_FOUND (182) | v5 only |

### 8.3 Common logged errors (v4)

| Situation | Code (ordinal) | Params |
|---|---|---|
| array read / non-strict write / `pop`/`shift` on empty / bad `remove`/`insert` index | ARRAY_OUT_OF_BOUND (96) | index, size |
| indexing or slicing a non-container | VALUE_IS_NOT_AN_ARRAY (92) | value (v3+) |
| unknown field read/write | UNKNOWN_FIELD (72) | object (or class name), field |
| visibility violation | PRIVATE_FIELD (78), PROTECTED_FIELD (79), PRIVATE/PROTECTED_STATIC_FIELD (80/81), PRIVATE/PROTECTED_METHOD (82/83) | class, member |
| dynamic write to final field | CANNOT_ASSIGN_FINAL_FIELD (107) | class, field |
| calling a non-function | CAN_NOT_EXECUTE_VALUE (58) | value |
| unknown method / static method / constructor | UNKNOWN_METHOD (69), UNKNOWN_STATIC_METHOD (70), UNKNOWN_CONSTRUCTOR (73) | class, `m(x, x)` |
| `++`/`--` on a non-number in a box | INVALID_OPERATOR (77) | e.g. `"a"++` |
| foreach over a non-iterable | NOT_ITERABLE (75) | value |
| `instanceof` with a non-class | INSTANCEOF_MUST_BE_CLASS (74) | – |
| `in` on a non-container | OPERATOR_IN_ON_INVALID_CONTAINER (139) | container |
| iterating/slicing an unbounded interval | CANNOT_ITERATE_UNBOUNDED_INTERVAL (140) | interval |
| user `string()` not returning a string | STRING_METHOD_MUST_RETURN_STRING (71) | class |
| typed-container argument / `as` mismatch (before the fatal cast) | WRONG_ARGUMENT_TYPE (98), IMPOSSIBLE_CAST_VALUES (130) | index, value, type, expected |
| v1 division by zero | DIVISION_BY_ZERO (57) | – |

### 8.4 Java exceptions mapped to errors (`AI.java:922-1044`)

Exceptions escaping user code are unwrapped (reflection/runtime wrappers, up to 20 levels) and
mapped: `ClassCastException` → IMPOSSIBLE_CAST(source type, target type) using LeekScript type
names (`integer`, `real`, `string`, `boolean`, `Array`, `Map`, `Set`, `Interval<integer>`,
`Interval<real>`, `Object`, `Function`, `big_integer`, user class name) or `?`;
`IllegalArgumentException` from a field write → IMPOSSIBLE_CAST; `NullPointerException` →
IMPOSSIBLE_CAST(`null`, owner type) or UNKNOWN_FIELD(`null`, field) for field access on null;
anything else → UNKNOWN_ERROR (99). **Open:** these parameters are scraped from JVM messages and
cannot always be reproduced; a reimplementation should emit the same codes with best-effort
parameters.

---

## 9. Determinism

1. **Randomness** (`AI.java:347-374`, `NumberClass.java:rand…`): one `java.util.Random` per AI.
   In fights it is seeded once at fight start with `mix64(fightSeed × 0x9E3779B97F4A7C15 + entityFid)`
   (64-bit wrapping arithmetic; `mix64(z)`: `z = (z ^ (z >>> 30)) × 0xBF58476D1CE4E5B9`,
   `z = (z ^ (z >>> 27)) × 0x94D049BB133111EB`, `z ^ (z >>> 31)`) (`gen:Fight.java:172-174,204`,
   `gen:Util.java:25-29`). Outside the generator the generator is unseeded (non-deterministic).
   * `java.util.Random`: state = (seed XOR 0x5DEECE66D) mod 2^48; `next(b)`: state = (state ×
     0x5DEECE66D + 0xB) mod 2^48, return the top b bits of the 48 as a signed i32;
     `nextDouble` = (next(26) × 2^27 + next(27)) × 2^-53; `nextInt(bound)`: u = next(31); if bound
     is a power of two → (bound × u) >> 31 (64-bit product); else loop { r = u mod bound; if
     `u − r + (bound − 1)` computed in i32 is ≥ 0 return r; u = next(31) }.
   * `rand()` = nextDouble.
   * `randInt(a, b)`: (lo, hi) = (min(a, b), max(a, b) − 1); when both fit in 32 bits, `getInt(lo,
     hi)`: if `hi − lo + 1 ≤ 0` (i32 arithmetic) return **0**, else `lo + nextInt(hi − lo + 1)`;
     otherwise `getLong(lo, hi)`: 0 if `hi − lo + 1 ≤ 0`, else `lo + trunc(nextDouble × (hi − lo +
     1))` (v5). Up to v4 both bounds are first converted to int (32 bits; `randInt(2^32, 2^33)` =
     0; LeekScript `bcc97d9`). So the upper bound is exclusive and `randInt(5, 5)` = 0.
   * `randReal(a, b)`/`randFloat`: lo + nextDouble × (hi − lo) with lo/hi ordered.
   * `shuffle` (and `arrayRandom`): seed' = `getInt(0, 2^31 − 2)` (one `nextInt(2^31 − 1)`), then Java
     `Collections.shuffle` with a fresh `Random(seed')`: for i from size down to 2, swap elements i−1
     and `nextInt(i)` (`ArrayLeekValue.java:608-616`).
2. **Time**: `getDate()` (`dd/MM/yyyy`), `getTime()` (`HH:mm:ss`), `getTimestamp()` (seconds) read
   the AI's date. In fights it is the fight state's creation date — constant during a fight but
   wall-clock based, formatted in the JVM default time zone (`SystemClass.java`,
   `gen:EntityAI.java:847-849`, `gen:State.java:186`). Not reproducible across replays.
3. **Iteration order** is always deterministic (arrays, insertion-ordered maps/sets/objects, class
   fields in declaration order). No hash-order dependence is observable.
4. **Non-deterministic in the reference**: `getUsedRAM()` and the exact point of OUT_OF_MEMORY
   (garbage-collector timing), the recursion depth reaching STACKOVERFLOW, `getDate/getTime`.
   `getOperations()` is deterministic.

---

## 10. Java numeric behaviour that leaks into the language

1. i64 wrapping on `+ - * ++ --`, unary minus, `\`; `MIN \ -1` = MIN, `MIN % -1` = 0, `abs(MIN)` =
   MIN (`NumberClass.java:abs`).
2. trunc (double → i64): toward zero, NaN → 0, saturation; used by typed integer slots, `\`, bit
   operators, `floor`/`ceil` results, `**` on integers.
3. trunc32 (to i32): used for array write indices, slices, comparator results, `randInt` bounds;
   long → i32 keeps the low 32 bits.
4. Shifts use the count modulo 64.
5. `%` on reals = fmod; `/` = IEEE.
6. `Math.round(x)` (`round`) = floor(x + 0.5) computed exactly (Java 7+ semantics: 0.49999999999999994
   rounds to 0), returns i64, NaN → 0, saturating; `floor`/`ceil` of reals → trunc of
   `Math.floor/ceil`; on integers they are identities (`NumberClass.java`).
7. `**` on integers = trunc of `Math.pow` (saturating, inexact above 2^53).
8. `Math.sin/cos/tan/asin/acos/atan/atan2/exp/log/log10/cbrt/pow/hypot/sqrt` and `log2(x) =
   log(x)/log(2)`: the reference's results come from the running JVM; HotSpot x86_64 serves
   `sin cos tan exp log log10 pow cbrt` from CPU-specific stubs (≤ 1 ulp from fdlibm, a known gap)
   and the others from fdlibm (bit-exact here) (stdlib §3 "Precision"). `sqrt` is correctly
   rounded.
9. Number printing = `Long.toString` and `Double.toString` (§5.2).
10. Strings are UTF-16; `charAt`/length/indexing/ordering are per code unit.

---

## 11. Version-gated behaviour in the same runtime (summary)

| Topic | v1 | v2–v3 | v4 | v5 (gated) |
|---|---|---|---|---|
| Arrays | PHP-like ordered hash (`LegacyArrayLeekValue`), assignment grows/creates keys | same | dense `ArrayLeekValue` + separate `Map` | same as v4 |
| Value semantics | assignment/argument **copies** containers; `@` = reference | reference semantics | reference | reference |
| `==` | loose `eq` | loose `eq` | strict | strict |
| `/` by zero | logs DIVISION_BY_ZERO, null | IEEE | IEEE | IEEE |
| `%` by integer zero | logs, null | fatal | fatal | fatal |
| real printing | DecimalFormat (locale) | Double.toString | Double.toString | Double.toString |
| `string(x)` builtin on non-strings | internal string | internal string | export | export |
| indexing a non-container | silent null | v3 logs VALUE_IS_NOT_AN_ARRAY | logs | logs |
| `+=` on non-local containers | in place only for legacy arrays | same | copy | in place everywhere |
| null → integer/real | 0 | 0 | 0 | IMPOSSIBLE_CAST |
| typed field/static default (string, containers…) | null | null | null | local default |
| parent 0-ary constructor | implicit call | implicit call | implicit call even with explicit `super(…)` | skipped when body calls `super(…)` |
| static field write visibility | unchecked | unchecked | unchecked | checked |

Sources: `AI.java:747-769,1821-1854,2153-2164,3755-3756`, `ValueClass.java:string`,
`LeekExpression.java:869-899`, `Box.java:182-191`, `AI.java:1894-1904`,
`ClassLeekValue.java:378-385`, `JavaWriter.java:805-810`.

---

## 12. Open points (collected)

1. `@` on a named-function parameter copies the argument in v2+ (§2.10.3) — confirm intended.
2. User classes have no parent class value: `instanceof Object`/`Value` on instances (§2.11.3).
3. big_integers reaching `integer()` (array write index, slice bound) hit a Java
   `RuntimeException` (§3.4); string → big conversion of a non-numeric string (§2.4.3); typed
   lambda-parameter casts (§6.5.3).
4. Foreach captured-variable sharing and the map/set concurrent-modification rule (incl. the
   "last iteration not detected" corner) lack tests (§6.3).
5. Recursion depth limit (§6.5) and RAM accounting/GC timing (§9.4) are environment-dependent.
6. Integer-interval slicing on unbounded intervals (§7.4.6).
7. Exact parameters of errors derived from Java exception messages (§8.4).
8. `Math.*` last-ulp behaviour (§10.8).
9. Static-field initialisation order across included files (§6.7).
