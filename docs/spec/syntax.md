# LeekScript — syntax and static-semantics specification

> Clean-room specification written from reading the official Java implementation
> (`upstream/leekscript`, upstream commit `14f4d10`). No code is reproduced; every rule is
> restated in prose. Citations `File.java:N` point into
> `src/main/java/leekscript/compiler/` unless another package is given (`common/…`, `test:…` =
> `src/test/java/test/…`). Where the implementation has a quirk that looks accidental, the spec
> still describes it (our analyzer must reproduce diagnostics exactly) and marks it **Quirk**.
> Unverified or ambiguous points are marked **Open:**.

Scope: language **version 4** (the default and highest public version) and **strict / non-strict**
mode. Version 5 additions are described where they touch the parser (they are all gated behind
`common/LanguageFeature.java`, every feature `since = 5`). Versions 1–3 are mentioned only where
the version number changes lexing or parsing.

---

## 0. Conventions

### 0.1 Versions and mode

1. Versions 1–5 exist. `LATEST_VERSION = 4` is the default and the highest version open to
   everyone; `MAX_VERSION = 5` is only accepted for owners in an allow-list
   (`LeekScript.java:17-33`). A file's version and strict flag come from the host and may be
   overridden by pragmas (§1.2).
2. "vN+" means "version ≥ N"; "v1–2" means versions 1 and 2.
3. Strict mode is orthogonal to the version. It changes analysis diagnostics (§9), never the
   grammar.

### 0.2 Positions

1. Lines are 1-based. Columns are 0-based and count UTF-16 code units (Java `char`s); a `\r`
   counts as a column. Only `\n` starts a new line (`LexicalParser.java:758-773`).
2. A *location* is `(file, startLine, startColumn, endLine, endColumn)` with an **inclusive** end
   column (`Location.java:20-26`). A token of text *w* that ends just before column *c* covers
   columns `c - len(w) … c - 1` on its line (`Token.java:24-32`).
   **Quirk:** the start column is computed from the token's *text length*, so (a) a multi-line
   string token gets a start column computed from the column where it ends, and (b) in v1–2 the
   keywords `and`/`or` are re-spelled `&&`/`||` (§2.4) and therefore get a 2-column range that
   starts one column late.
3. Diagnostics are serialised as `[level, path, startLine, startCol, endLine, endCol, errorOrdinal,
   params?]` with level `0 = error`, `1 = warning` (`AnalyzeError.java:44-57`). The error code
   is the ordinal of `common/Error.java`; ordinals must be kept identical.
4. "Reported at token *t*" means the location of *t*. Many parser errors are raised *after* the
   offending token has been consumed and are therefore reported at the **next** token; this is
   called out as "reported at the token after …".

### 0.3 Token vocabulary used in this document

The lexer produces tokens of these kinds (`TokenType.java`):

| kind | meaning |
|---|---|
| `IDENT` | identifier (Java name `STRING`) |
| `STRING_LIT` | string literal, quotes included (Java name `VAR_STRING`) |
| `NUMBER` | number literal text |
| `OPERATOR` | operator text (see §2.7), also `xor`, `instanceof`, and `&&`/`||` produced by `and`/`or` |
| `ARROW` | `->` or `=>` (both spellings are the same token kind everywhere) |
| `DOT`, `DOT_DOT` | `.`, `..` |
| `LPAREN RPAREN LBRACKET RBRACKET LBRACE RBRACE COMMA SEMI` | `( ) [ ] { } , ;` |
| `INFINITY`, `PI` | `∞`, `π` |
| keyword kinds | one per keyword (`VAR`, `IF`, `CLASS`, …), §2.4 |
| `EOF` | synthetic end-of-file token, located at the final line/column |

In grammar rules, quoted text (`'if'`) means "a token of that keyword kind" unless stated
otherwise; `Ident` means an `IDENT` token.

---

## 1. Source text

### 1.1 Encoding

1. Source is a sequence of UTF-16 code units. Characters outside the BMP are two units; neither
   unit is valid anywhere except inside strings and comments (each produces `INVALID_CHAR`,
   §2.9).

### 1.2 Pragmas

Pragmas are read from the raw text before lexing (`PragmaParser.java:30-41`).

1. Split the source on `\n`; a byte order mark at the start of the first line is skipped. A line
   is a pragma iff it **starts outside** any block comment and any string, and the **whole line**
   matches: optional whitespace, `//`, optional whitespace, `@`, a name
   `[A-Za-z_][A-Za-z0-9_]*`, optionally (optional whitespace, `:`, optional whitespace, a value
   of one or more non-whitespace characters), optional trailing whitespace
   (`PragmaParser.java:22-24`). What is open at the end of each line follows the lexer's rules
   (LeekScript `87f304f`, checked with the oracle): a `//` outside strings ends the line; `/*`
   opens a block comment closed by `*/` (v1: `/*/` is a whole comment); `'` and `"` open a string
   closed by the same quote, `\` escaping the next character; in v5 `${` inside a `"` string opens
   an interpolation whose code may hold strings and `{ }` pairs. The lines are read in the
   file's version, changed by each valid `@version` pragma for the lines after it.
2. Pragmas are processed in file order (`PragmaParser.java:94-137`):
   1. `version`: if a version pragma was already accepted → error `PRAGMA_DUPLICATE` (param
      `"version"`). Else the value must parse as a Java `int` *v* that the owner may use
      (`1 ≤ v ≤ 4`, or `≤ 5` with unreleased access); otherwise error `PRAGMA_INVALID_VALUE`
      (params `"version"`, value or `""`) and the pragma is ignored (a later valid one still
      counts).
   2. `strict`: duplicate → `PRAGMA_DUPLICATE` (`"strict"`); a value present → `PRAGMA_INVALID_VALUE`
      (`"strict"`, value); else strict mode on.
   3. any other name → **warning** `PRAGMA_UNKNOWN` (param: name).
3. Pragma diagnostic location: the pragma's line, start column = (index of the first `@` in the
   line) + 1, end column = line length + 1. **Quirk:** these columns are 1-based and end-exclusive,
   unlike every other location (`PragmaParser.java:26,38,102`).
4. Afterwards, if the resulting version is not usable by the owner, it silently falls back to 4
   (`PragmaParser.java:146-148`).

---

## 2. Lexical structure

The lexer is a single left-to-right pass (`LexicalParser.java:186-251`). At each position it
tries, in order: whitespace, identifier (ASCII start), number, string, comment, operator,
punctuation, special identifier (`∞`, `π`), identifier (non-ASCII start); if nothing matches it
reports `INVALID_CHAR` at the current position (zero-width location `line, col`) and skips one
code unit.

### 2.1 Whitespace and newlines

1. Whitespace = space, `\t`, `\r`, `\n`, U+00A0 (NBSP) (`LexicalParser.java:194`). Nothing
   else (no form feed, vertical tab, BOM, other Unicode spaces — those are `INVALID_CHAR`).
2. Newlines are **not** tokens. Statement boundaries are found by the parser (§3.3). The only
   place where a line break matters to the parser is the v5 rule for `return` (§4.7) and the
   adjacency tests of §6.3 (which compare positions, so a line break breaks adjacency).

### 2.2 Comments

1. `//` starts a line comment that runs to (and consumes) the next `\n` or the end of file
   (`LexicalParser.java:701-705`).
2. `/*` starts a block comment that runs to the first following `*/` (consumed). An
   unterminated block comment silently consumes the rest of the file — **no diagnostic**
   (`LexicalParser.java:707-720`). Block comments do not nest.
3. v1 only: if the character right after `/*` is `/`, the comment is just `/*/`
   (`LexicalParser.java:711-714`; `test:TestComments.java:20-22`).
4. A `/` followed by `/` or `*` always starts a comment (there is no regex literal).

### 2.3 Identifiers

1. Identifier characters (`LexicalParser.java:36-47,445-465`):
   - ASCII `A–Z a–z 0–9 _`;
   - Latin-1 letters U+00C0–U+00D6, U+00D8–U+00DD, U+00E0–U+00F6, U+00F8–U+00FD, U+00FF, and
     U+0152–U+0153 (`Œ œ`). (Excluded: `× ÷ Þ ß þ` and everything else.)
2. An identifier is a maximal run of identifier characters whose first character is not an ASCII
   digit (a leading digit starts a number, §2.5). A non-ASCII letter may start an identifier.
3. The run is then looked up in the keyword table (§2.4); if it is not an active keyword it
   becomes an `IDENT` token with its original spelling. Identifiers are case-sensitive.
4. `∞` (U+221E) and `π` (U+03C0) are single-character tokens `INFINITY`/`PI`, not identifier
   characters (`LexicalParser.java:430-443`); `a∞` is `a` followed by `∞`.

### 2.4 Keywords

Keyword table (`LexicalParser.java:70-141`): each word has a minimum version; below it the word
is an ordinary identifier.

| since | words |
|---|---|
| v1 | `and` `or` `xor` `as` `var` `global` `return` `for` `if` `while` `in` `break` `continue` `true` `false` `do` `function` `not` `null` `else` `include` |
| v2 | `instanceof` `constructor` `static` `super` `class` `extends` `new` `this` `private` `protected` `public` |
| v3 | `final` `abstract` `await` `import` `export` `goto` `switch` `catch` `const` `char` `enum` `eval` `case` `float` `double` `byte` `try` `void` `with` `yield` `finally` `interface` `long` `let` `native` `package` `implements` `int` `short` `throws` `throw` `transient` `volatile` `default` `synchronized` `typeof` |
| v5 | `match` |

Rules:

1. **Case.** v3+: lookup is case-sensitive. v1–2: lookup uses the lower-cased word, so `IF`,
   `While`, `Include` are keywords; the emitted token keeps the original spelling
   (`LexicalParser.java:477-495`). Exception: in v1–2 `class` is a keyword only when spelled
   exactly `class` (so `Class` stays an identifier, `LexicalParser.java:488-491`).
2. **Token kinds.** `and` → `OPERATOR` with text `&&`; `or` → `OPERATOR` with text `||`; `xor`
   and `instanceof` → `OPERATOR` with their own text; every other keyword → its own kind.
   **Quirk:** `transient` gets the kind of `throws` (`LexicalParser.java:136`); no parser rule
   distinguishes them.
3. Only these keywords have grammar roles in v4: `var global return for if else while do break
   continue function class extends constructor static final public private protected new this
   super true false null not in as instanceof and or xor include switch case default` (+ `void`
   as a type name). All others are reserved only (using one as a name is an error, §8). v5 adds
   roles for `import export package match` and the soft words below.
4. **Soft keywords** (plain identifiers given meaning by context): `is` and `is not` (§6.6),
   `from` (v5 imports), `depends`/`test` (v5 package headers), `_` (v5 match default), and the
   type names `void boolean any integer real string big_integer Class Object Array Set Map
   Function` (§5).
5. **Reserved-word list** (`LexicalParser.java:148`): `abstract and as await break byte case catch
   char class const constructor continue default do double else enum eval export extends false
   final finally float for function global goto if implements import in instanceof int interface
   let long native new not null or package private protected public return short static super
   switch synchronized this throw throws transient true try typeof var void volatile while with
   xor yield`. (Note: `include` and `match` are not in it.) It is used by the "is this a keyword"
   test of §7.6: v3+ → token is not an `IDENT` *and* its text is in the list; v1–2 → the
   lower-cased text is in the list, whatever the token kind (`WordCompiler.java:3445-3456`).
6. Several parser checks compare the token **text** to a lowercase spelling (`var` in `for`
   headers, `in`, `if` after `else`, `while` after `do`, class modifiers). In v1–2 an
   uppercase keyword (e.g. `VAR`, `IN`) has the right kind but the wrong text and fails these
   checks. **Quirk**, listed per rule below.

### 2.5 Number literals

**Token shape** (`LexicalParser.java:500-549`):

1. Starts with an ASCII digit.
2. Continues while the next character is an identifier character (§2.3 — letters included, so
   `12abc`, `0xFF`, `1e5`, `12L`, `1_000` are each one token), or
3. a `+` or `-` whose **immediately preceding character is lowercase `e` or `p`** (so `1e-5`,
   `0x1p+3`; but `1E-5` stops before `-`, and `0x1e+5` is one token), or
4. a `.` that is not followed by another `.` (so `1..5` is `1` `..` `5`). Only one `.` is taken:
   at a second `.` the lexer reports `INVALID_CHAR` at that dot (1-column range) and ends the
   token before it; the dot is then lexed normally (`DOT` in v2+, `INVALID_CHAR` again in v1).
   Consequently `12.foo` is the single token `12.foo` (and fails conversion, below):
   `return -12.class` → `INVALID_NUMBER` (`test:` TestNumber).

**Value** (computed by the parser, `WordCompiler.java:2811-2846`). Let *s* be the token text and
*sign* the folded unary minus if any (§6.4 rule 3):

1. If *s* contains `__` → error `MULTIPLE_NUMERIC_SEPARATORS` at the token; continue.
2. If *s* ends with uppercase `L` → **big integer** literal (`big_integer`): drop the `L`, delete
   all `_`, then radix 16 if the result starts with `0x`, radix 2 if with `0b`, else 10 (strip the
   two-letter prefix); parse an arbitrary-precision integer of that radix, with *sign*. On failure
   → error `INVALID_NUMBER` at the token (value 0). No version check in the parser.
3. Otherwise: radix 16 if *s* starts with `0x`, 2 if `0b`, else 10 (lowercase prefixes only);
   delete `_`, strip the prefix, parse as a **signed 64-bit integer** in that radix, with *sign*
   → `integer` literal.
4. If that fails: delete `_` from the full text (prefix kept) and parse it, with *sign*, using
   Java `Double.parseDouble` syntax → `real` literal. That syntax accepts: decimal digits with
   optional fraction and optional exponent `[eE][+-]?digits`; a trailing `.` (`1.` = 1.0); an
   optional final type letter `f F d D` (`12f` = 12.0); hexadecimal floating literals
   `0x`/`0X` hexdigits [`.` hexdigits] **with a mandatory binary exponent** `[pP][+-]?digits`
   (`0x1.8p1` = 3.0).
5. If that fails → error `INVALID_NUMBER` at the token (value integer 0).

Consequences: no octal (`010` = 10); `0X10`, `0B1` are invalid; decimal integers beyond 64 bits
become reals (`9223372036854775808` → `9.223372036854776E18`) but hexadecimal/binary ones beyond
63 bits are `INVALID_NUMBER`; `-9223372036854775808` is a valid integer because the sign is
folded before parsing; `12l` (lowercase) is invalid; `1_000.5` = 1000.5; `0_x_ff` is invalid
(the prefix test runs before `_` removal); `0x_FF` = 255; a trailing `_` is accepted.

### 2.6 String literals

**Token shape** (`LexicalParser.java:551-607`):

1. Delimited by `"` or `'`; the closing quote must be the same character.
2. A backslash toggles an "escaped" state; a quote equal to the opener closes the string only
   when not escaped. Any character, including raw newlines, may appear inside (multi-line strings
   are allowed).
3. Unterminated → error `STRING_NOT_CLOSED` at the end-of-file position (zero-width), and the
   lexer then also reports `INVALID_CHAR` at the same position (the dispatch falls through after
   the failed string attempt). Only the first error matters for "does it compile" (§8.1).

**Value** (escape decoding happens in code generation, `expression/LeekString.java:65-107`).
Process the raw content (between the quotes) left to right:

1. `\` followed by `n` → newline; `\` followed by `t` → tab.
2. v2+: `\"` → `"` (in either quote style).
3. v5, double-quoted strings only: `\$` → `$`.
4. v2+: `\\` → one backslash. Any other `\x` → backslash kept, then `x` processed normally (so
   `'it\'s'` is `it\'s` with the backslash; `\r`, `A` are literal).
5. v1: every backslash not starting `\n`/`\t` is kept (so `"\\"` is two backslashes and `\"` is
   backslash + quote).
6. Every other character, including raw newlines, stands for itself.

**v5 interpolation** (`LexicalParser.java:558-698`): in v5, inside a **double-quoted** string, an
unescaped `${` starts an embedded expression ending at the matching `}` (braces inside the
expression balance; nested strings are lexed as tokens). The lexer emits the token sequence
`( "chunk0" + ( expr ) + "chunk1" … )`: the first literal chunk is always emitted (even empty, to
make the result a string), later empty chunks are omitted. `${}` → error `VALUE_EXPECTED` from
`$` to `}` and nothing is emitted for it; a `${` never closed → `STRING_NOT_CLOSED` on the two
characters `${` (errors inside the expression are reported after it); an unclosed string →
`STRING_NOT_CLOSED` at end of file. In v1–4 `${` is ordinary text.

### 2.7 Operators and punctuation

Operator tokens, longest match decided by explicit look-ahead (`LexicalParser.java:326-417`):

| first char | tokens produced |
|---|---|
| `:` `~` `@` | `:` `~` `@` (always single) |
| `&` | `&&` `&=` `&` |
| `\|` | `\|\|` `\|=` `\|` |
| `+` | `++` `+=` `+` |
| `-` | `->` (ARROW) `--` `-=` `-` |
| `*` | `**=` `**` `*=` `*` |
| `/` | `/=` `/` (when not a comment) |
| `\` | `\=` `\` |
| `%` | `%=` `%` |
| `=` | `=>` (ARROW) `===` `==` `=` |
| `!` | `!==` `!=` `!` |
| `<` | `<<<=` `<<<` `<<=` `<<` `<=` `<` |
| `>` | `>>>=` (only if all four chars present) `>=` `>` |
| `^` | `^=` `^` |
| `?` | `??=` `??` `?` |
| `.` | `..` (DOT_DOT); `.` (DOT) **v2+ only** — in v1 a lone `.` is `INVALID_CHAR` |

Punctuation: `( ) [ ] { } , ;` (`LexicalParser.java:223-242`).

Rules:

1. `>>`, `>>>` and `>>=` are **never** single tokens; the parser assembles them from `>` and
   `>=` tokens (§6.5 rule 6). This lets `Array<Array<integer>>` close two type lists.
2. `<<<` and `<<<=` are tokens but map to no operator (§6.5 rule 7).
3. Consequences of greedy lexing worth knowing: `x=>1` contains an ARROW; `a-->b` is
   `a -- > b`; `a&&=b` is `a && = b`; `|||` is `|| |`.

### 2.8 End of file

After the last token the stream yields a synthetic `EOF` token located at the final position;
reading past the end keeps returning it (`LexicalParserTokenStream.java:79-124`).

### 2.9 Lexical diagnostics (complete)

| code | level | condition | location |
|---|---|---|---|
| `INVALID_CHAR` | error | character that starts no token | zero-width at the character |
| `INVALID_CHAR` | error | second `.` inside a number | 1 column at that dot |
| `STRING_NOT_CLOSED` | error | unterminated string (+ a following `INVALID_CHAR`) | zero-width at EOF |
| `STRING_NOT_CLOSED` | error | v5 unclosed `${` | the 2 chars `${` |
| `VALUE_EXPECTED` | error | v5 empty `${}` | `$` … `}` |

Lexical errors never stop lexing (`LexicalParser.java:247-248`).

---

## 3. Program structure and the parse driver

### 3.1 Phases

1. **Pragmas** (§1.2), then **lex** (§2).
2. **First pass** — a flat token scan that pre-registers top-level declarations so they can be
   used before their textual position (hoisting) (`WordCompiler.java:283-533`), §3.2.
3. **Second pass** — the real parse, statement by statement, building blocks
   (`WordCompiler.java:575-615`).
4. **Analysis** — `preAnalyze` (name resolution) then `analyze` (types, warnings)
   (`WordCompiler.java:617-623`); see §7 and §9.

Errors are collected in the file's error list; a *fatal* parse error (thrown
`LeekCompilerException`) aborts parsing at that point. In the tables of §8 every parser error
is marked **fatal** or **recoverable**. More than 10 000 collected diagnostics → fatal
`TOO_MUCH_ERRORS` at EOF (`WordCompiler.java:3536-3545`).

### 3.2 First pass (hoisting)

The first pass walks the whole token list once (`WordCompiler.java:293-527`). It first collects
every `IDENT` that directly follows a `class` token (class names, used to disambiguate `global
ClassName name`). Then, at each token:

1. `include` (v1–4): if followed by `(`, it must be followed by a `STRING_LIT` (else fatal
   `AI_NAME_EXPECTED` at that token); the named file is loaded and itself first-passed
   (§7.9); unknown file → error `AI_NOT_EXISTING` (param: name) spanning from `include` to the
   token after the string; then a `)` is required (fatal `CLOSING_PARENTHESIS_EXPECTED`, reported
   at the token after). Without `(` the first pass ignores it (the second pass reports).
   In v5 `include` → error `INCLUDE_REMOVED_IN_V5` at the keyword and the parenthesised argument
   is skipped.
2. `global`: skip an optional type (§5; a not-yet-defined class name followed by another
   identifier also counts as a type), then the name token; register it as a global unless
   unavailable (§7.6) → error `VARIABLE_NAME_UNAVAILABLE` (param: name) at the name. Skip an
   `= expr` initialiser by parsing it. Repeat for each `, name [= expr]`.
3. `function`: the next token is the name. If it is `(` or `<` this is not a declaration
   (anonymous function / `Function<…>` type) — continue. If the name is unavailable (§7.6) →
   **fatal** `FUNCTION_NAME_UNAVAILABLE` at the token after the name. Count the parameters
   (an optional `@` then one token per parameter, skipping `= default` expressions by bracket
   matching, optional commas) and register *name/parameter-count*; skip the body to its matching
   `}`. If the token after the name is not `(` → error `OPENING_PARENTHESIS_EXPECTED`; if the
   list is not closed by `)` → error `PARENTHESIS_EXPECTED_AFTER_PARAMETERS`.
4. `class` followed by an `IDENT`: if a class of that name is already defined (or, v5, the name
   is already bound in the module) → **fatal** `VARIABLE_NAME_UNAVAILABLE` (param: name) at the
   name; else define the class. Skip the body to its matching `}`.
5. v5 only: `export`, `import`, exported `var`/typed declarations are registered (§10).
6. Any other token is skipped. Note the scan does **not** track blocks: a `global`, `include`,
   `function` or `class` nested inside an `if`/loop body at top level (or inside a top-level
   anonymous-function body) is registered too; the second pass then reports it as misplaced.
   Function and class *bodies* are skipped, so nothing inside them is registered.

### 3.3 Second pass: statements, blocks and termination

The parser keeps a *current block*. The main loop (`WordCompiler.java:581-609`) repeats:
(a) close every finished brace-less block (*end current instruction*, below); (b) parse one
statement (`compileWord`, `WordCompiler.java:672-869`), which adds an instruction to the
current block or opens a new block.

**Statement termination.** There is no statement terminator in the grammar:

1. A statement ends where its parse stops: an expression stops at the first token that cannot
   continue it (§6.1), so `a = 1 b = 2` is two statements and so is `a = 1` newline `b = 2`.
2. After a declaration, `return`, `break`, `continue`, `global`, expression statement, class
   member, `do…while(…)`, include/import, one optional `;` is consumed.
3. A `;` met where a statement starts is an *empty statement*: it marks the current block as
   *full* (so a brace-less body such as `for (…) ;` or `else ;` is closed and empty)
   (`WordCompiler.java:680-683`).
4. **Pitfalls that follow from rule 1** (all faithful to the implementation): a `(` or `[`
   starting the next line continues the previous expression as a call/index (`f()` newline
   `(g)()` is `f()(g)()`); `++`/`--` at the start of a line after a complete expression are
   postfix on the previous line (`a` newline `++b` is `a++; b`); a unary `-` at the start of a
   line is a binary minus.

**Blocks.** Statement bodies (`if`, `else`, `while`, `for`, `do`) are either braced or
brace-less:

1. Braced: the body runs until the matching `}`. A `}` closes the current block; if the current
   block is not braced or is the main block → error `NO_BLOC_TO_CLOSE` at the `}` (recoverable,
   the `}` is skipped) (`WordCompiler.java:684-701`).
2. Brace-less: the body is exactly one statement. When the current brace-less block has received
   an instruction (or was marked full by `;`), it is closed, recursively upwards through
   enclosing brace-less blocks (`bloc/AbstractLeekBlock.java:137-149`).
3. A brace-less `do` body is not closed automatically: once full, the parser reads its
   `while (…)` (§4.5) unless the next token is `else` (which may still attach to an `if` that is
   the `do` body) (`WordCompiler.java:1684-1691`).
4. At end of file (`WordCompiler.java:594-609`): remaining brace-less blocks are closed (a
   pending brace-less `do` reads its `while`, failing with `WHILE_EXPECTED_AFTER_DO`); a
   brace-less block that never received its statement → **fatal** `NO_BLOC_TO_CLOSE`; any
   braced block still open → **fatal** `OPEN_BLOC_REMAINING` (both at EOF).
5. **Bare blocks**: v1–4 have no block statement. A `{` at statement start is parsed as an
   expression statement, i.e. an object literal (v2+; v1: `VALUE_EXPECTED`), so `{ var a }` →
   `KEYWORD_UNEXPECTED`, `{ x = 1 }` → `UNCOMPLETE_EXPRESSION`. v5 (`SCOPE_BLOCK`): a `{` at
   statement start opens a scope block unless it looks like an object literal: `{}` followed by
   an operator, `.`, `[`, `(`, `in`, `not in`, `as` or `is`; or `{` followed by an
   `IDENT`/`STRING_LIT`/`NUMBER` and `:` (`WordCompiler.java:211-228,702-710`).

**Unreachable code.** After an instruction that ends control flow in its block (`return`,
`break`, `continue`, and blocks that end in one on every path), adding another instruction to
the same block reports `CANT_ADD_INSTRUCTION_AFTER_BREAK` at that instruction
(`bloc/AbstractLeekBlock.java:102-108`; details §9).

---

## 4. Statements

### 4.1 Statement dispatch

`compileWord` decides by the first token (`WordCompiler.java:672-869`):

| first token | statement |
|---|---|
| `;` | empty statement (§3.3) |
| `}` | close block (§3.3) |
| `{` | v5 scope block (§3.3), else expression statement |
| `var` | variable declaration (§4.2) |
| `global` | global declaration (§4.3) |
| `return` | return (§4.7) |
| `for` / `while` / `do` / `if` / `else` / `switch` | §4.4–4.6 |
| `class` | class declaration if v2+ **and** the current block is the main block (§4.10); otherwise falls through to "other" |
| `break` / `continue` | §4.8 |
| `function` | function declaration (§4.9), unless the next token is `<` (a `Function<…>` type; falls through) |
| `export` / `import` | v5 modules (§10); in v1–4 `export` → error `KEYWORD_UNEXPECTED` at it, skipped; `import` → error `KEYWORD_UNEXPECTED` (first pass only) and the statement tokens are consumed |
| `include` | include (§4.11) |
| `@` + `IDENT` | v4+: annotations (§4.12), when followed by a declaration |
| other | typed declaration or expression statement (below) |

"Other": speculatively parse a type (§5) with *first = true* (no leading `null`). If a type was
parsed **and** the next token is an `IDENT`, this is a typed variable declaration (§4.2).
Otherwise rewind and parse an expression statement. Special case: a statement starting with
`null |` is tried as a type `null | T` followed by an `IDENT`; if that fails (or produced
errors) the attempt is discarded with its errors and the statement is re-read as an expression
(`WordCompiler.java:832-868`).

Expression statement: `Expr [';']` read with the *statement* flag (§6.1 rule 9).

### 4.2 Local variable declarations

```
VarDecl      ::= ( 'var' | Type ) VarItem ( ',' VarItem )* [';']
VarItem      ::= Ident [ '=' Expr ]
```

1. After `var`/the type, the name must be an `IDENT`. Otherwise **fatal**: if the token's text
   is a lexer keyword (§2.4, case-insensitive) → `VARIABLE_NAME_UNAVAILABLE` (param: the text),
   else `VAR_NAME_EXPECTED`; reported at that token (`WordCompiler.java:2003-2020`). `and`/`or`
   arrive as `&&`/`||` and give `VAR_NAME_EXPECTED`.
2. The type, when present, applies to every item.
3. Initialisers are expressions that stop at a top-level `,` (an expression never contains a
   comma operator). For the **first** item only, *list mode* is disabled when an ARROW token
   occurs anywhere after the `=` before an unmatched `)` (`LexicalParserTokenStream.java:30-56,
   167-174`; `WordCompiler.java:2023-2027`); this only affects multi-parameter lambda detection
   (§6.8 rule 2b). **Quirk / Open:** because the look-ahead is not limited to the statement, an
   ARROW anywhere later in the file (e.g. a later `function f() -> integer`) disables list mode,
   so `var a = x, b = 2` (first initialiser a bare identifier) is then read as the start of the
   lambda `x, b => …` and fails with `PARAMETER_NAME_EXPECTED`/`ARROW_EXPECTED`. Not covered by
   upstream tests.
4. Name-level checks (redeclaration, shadowing) happen at analysis (§7.6).
5. v5: `export var …` at module level declares a module field (§10).

### 4.3 Global declarations

```
GlobalDecl ::= 'global' [ Type ] GlobalItem ( ',' GlobalItem )* [';']
GlobalItem ::= Ident [ '=' Expr ]
```

1. Only in the main block: otherwise **fatal** `GLOBAL_ONLY_IN_MAIN_BLOCK` at the name token
   (`WordCompiler.java:1751-1753`). (The first pass has already registered it, §3.2.)
2. First name not an `IDENT` → **fatal** `VARIABLE_NAME_UNAVAILABLE` (keyword text) or
   `VAR_NAME_EXPECTED_AFTER_GLOBAL`; subsequent names → `VARIABLE_NAME_UNAVAILABLE` or
   `VAR_NAME_EXPECTED` (`WordCompiler.java:1754-1776`). `global void = 2` reads `void` as the
   type and then fails on `=` with `VAR_NAME_EXPECTED_AFTER_GLOBAL`.
3. Unavailable names (duplicates, keywords…) are reported by the first pass (§3.2 rule 2).
4. Semantics (for reference): the initialiser runs once, the first time the statement executes;
   the variable persists across turns.

### 4.4 `if` / `else`

```
If   ::= 'if' '(' Expr ')' Body
Else ::= 'else' [ 'if' '(' Expr ')' ] Body
Body ::= '{' Statement* '}' | ';' | Statement
```

1. `(` and `)` are required: **fatal** `OPENING_PARENTHESIS_EXPECTED` / `CLOSING_PARENTHESIS_EXPECTED`,
   reported at the token after the offending one (`WordCompiler.java:1722-1742`).
2. `if (c);` has an empty body.
3. `else` attaches to the *last opened conditional* of the current block: the last instruction
   of the current block if it is an `if`/`else if`; if that conditional is brace-less, descend
   into its own last instruction recursively and prefer the innermost conditional found (dangling
   `else` binds to the nearest `if`) (`bloc/AbstractLeekBlock.java:70-85`). If there is none, or
   it is a plain `else` → **fatal** `NO_IF_BLOCK` at the token after `else`
   (`WordCompiler.java:1693-1720`).
4. `else if` is recognised by the text `if` (v1–2 `IF` → **Quirk**: not recognised, treated as
   `else` followed by an `if` statement body).
5. The `else` block is added to the parent of the conditional it attaches to.

### 4.5 Loops

```
While   ::= 'while' '(' Expr ')' Body
DoWhile ::= 'do' Body 'while' '(' Expr ')' [';']
For     ::= 'for' '(' ForHead ')' Body
ForHead ::= Decl? Ref? Ident '=' Expr ';' Expr ';' Expr          (* classic *)
          | Decl? Ref? Ident 'in' Expr                            (* foreach value *)
          | Decl? Ref? Ident ':' Decl? Ref? Ident 'in' Expr       (* foreach key : value *)
Decl    ::= 'var' | Type
Ref     ::= '@'
V5For   ::= 'for' Expr Body                                       (* v5, implicit `it` *)
```

1. `while`: parentheses required (fatal, as §4.4 rule 1). `while (c);` → empty body
   (`WordCompiler.java:1530-1552`).
2. `do`: body braced or one statement; then the text `while` is required (**fatal**
   `WHILE_EXPECTED_AFTER_DO`, at the token after), `(` and `)` (fatal), optional `;`
   (`WordCompiler.java:1654-1677`). `do while (c);` → `WHILE_EXPECTED_AFTER_DO` (the `while`
   statement became the body).
3. `for` (`WordCompiler.java:1377-1528`):
   1. v5 without `(`: `for Expr Body`, iterating with an implicit variable `it` (located on the
      `for` keyword). In v1–4 a missing `(` → fatal `OPENING_PARENTHESIS_EXPECTED`.
   2. Optional declaration: a type, or the text `var` (v1–2 `VAR` → **Quirk** not recognised →
      the next check fails). Optional `@` (v2+ → warning `REFERENCE_DEPRECATED` at the `@`).
   3. Then an `IDENT` is required (**fatal** `VARIABLE_NAME_EXPECTED` at the offending token).
   4. Next token text `:` → key/value form: repeat steps 2–3 for the value variable, then the text
      `in` is required (**fatal** `KEYWORD_IN_EXPECTED`, at the token after), then the iterable
      expression.
   5. Text `in` → value form, then the iterable.
   6. Text `=` → classic form: init expression, `;` (**fatal** `END_OF_INSTRUCTION_EXPECTED`,
      token after), condition expression, `;` (same), increment expression. All three parts are
      required (an empty part yields `UNCOMPLETE_EXPRESSION` and then a fatal error on the
      following check). An increment that is a bare variable or an operator-less expression →
      **fatal** `UNCOMPLETE_EXPRESSION` at the current token (`WordCompiler.java:1508-1511`).
      Only one variable may be initialised.
   7. Anything else → **fatal** `KEYWORD_UNEXPECTED` at the token after the variable.
   8. Then `)` (**fatal** `CLOSING_PARENTHESIS_EXPECTED`, token after), then the body (braced, or
      brace-less; a following `;` gives an empty body).
   9. Without `var`/type the loop assigns an existing variable (or global).
4. The iterable / init are parsed in the enclosing scope, before the loop block is opened.

### 4.6 `switch` (v3+)

```
Switch ::= 'switch' '(' Expr ')' '{' Clause* '}'
Clause ::= Label+ Statement*
Label  ::= 'case' Expr ':' | 'default' ':'
```

1. `(`, `)`, `{` required (**fatal** `OPENING_PARENTHESIS_EXPECTED` / `CLOSING_PARENTHESIS_EXPECTED`
   / `OPENING_CURLY_BRACKET_EXPECTED`, token after) (`WordCompiler.java:1554-1652`).
2. A case value is an expression; it stops at `:` because no ternary is open (§6.6). The token
   after it must have text `:` → else **fatal** `COLON_EXPECTED_AFTER_CASE` at that token; same
   after `default`.
3. Several labels may precede one body. A second `default` in the same switch → error
   `SWITCH_DUPLICATE_DEFAULT` at that `default` (recoverable).
4. A clause must start with `case`/`default`, else **fatal** `CASE_OR_DEFAULT_EXPECTED` at the
   current token.
5. Clause body: statements until `case`, `default` or `}` *at the clause-body level* (nested
   blocks are parsed normally). Fall-through semantics are C-like; `break` exits the switch.
6. Missing final `}` (end of file reached) → error `OPEN_BLOC_REMAINING` at the `switch` token.
7. In v1–2, `switch`/`case`/`default` are identifiers.

### 4.7 `return`

```
Return ::= 'return' [ '?' ] [ Expr ] [';']
```

1. `return?` (the `?` may be separated by spaces): *optional return* — returns the value only if
   it is truthy, otherwise execution continues; a bare `return?` returns null like `return` but is
   not treated as ending control flow (`instruction/LeekReturnInstruction.java:165-213`;
   `test:TestFunction.java:534-545`).
2. The value is absent when the next token is `;` or `}`. v1–4: otherwise the next expression is
   the value **even if it is on the next line** (`if (x) return` newline `foo()` returns
   `foo()`). v5 (`RETURN_ENDS_AT_NEWLINE`): no value if the next token starts on a later line
   than `return`/`?` ends (`WordCompiler.java:718-739`).
3. Allowed everywhere, including the main block (it ends the turn's program).

### 4.8 `break` / `continue`

```
Break ::= 'break' [';']        Continue ::= 'continue' [';']
```

1. No labels.
2. `break` outside any loop or `switch` (searching enclosing blocks up to, but not through, a
   function boundary) → error `BREAK_OUT_OF_LOOP` at the keyword (recoverable)
   (`WordCompiler.java:756-765`).
3. `continue` needs an enclosing **loop** (a `switch` does not count) → else error
   `CONTINUE_OUT_OF_LOOP` at the keyword (`WordCompiler.java:766-779`).

### 4.9 Function declarations

```
FunctionDecl ::= 'function' Ident [ TypeParams ] '(' Params ')' [ ARROW ReturnSpec ] '{' Statement* '}'
Params       ::= ( Param [','] )*
Param        ::= [ Type ] [ '@' ] Ident [ '=' Expr ]
ReturnSpec   ::= Type | Ident 'is' Type                      (* type guard: v5 *)
TypeParams   ::= '<' Ident ( ',' Ident )* '>'                (* v5 generics *)
```

(`WordCompiler.java:1013-1147`)

1. Only in the main block: otherwise error `FUNCTION_ONLY_IN_MAIN_BLOCK` at the name token
   (recoverable; the function is still parsed).
2. Name not an `IDENT` → **fatal** `FUNCTION_NAME_EXPECTED` at that token. Name unavailable for a
   function declaration (§7.6) → **fatal** `FUNCTION_NAME_UNAVAILABLE` at the token after the
   name.
3. Not followed by `(` → **fatal** `OPENING_PARENTHESIS_EXPECTED` (token after) — except the
   v1–2 spelling `Function` (a keyword there), which is then treated as a type.
   In v4, `function id<T>(…)` also gives `OPENING_PARENTHESIS_EXPECTED` (generics are v5).
4. Parameters: optional type; optional `@` (v2+ → warning `REFERENCE_DEPRECATED` at the `@`);
   name. Commas between parameters are **optional** (`function f(a b)` declares two).
   If the token after the type is not an `IDENT` and the "type" was a single plain type token
   (e.g. a class name or `integer`), that token is taken as the parameter **name** instead
   (`function f(integer)` declares a parameter named `integer`). Otherwise → error
   `PARAMETER_NAME_EXPECTED` at the token, which is skipped.
5. Default values: `= Expr` (expression in list mode). Ordering rules (defaults at the end) are
   checked at analysis (`DEFAULT_ARGUMENT_NOT_END`, §9).
6. After the list a `)` is required → else error `PARENTHESIS_EXPECTED_AFTER_PARAMETERS` at the
   token after (recoverable).
7. Return type: `->` or `=>` then a mandatory type (error `TYPE_EXPECTED` if absent). v5
   (`TYPE_GUARDS`): `-> p is T` declares a type guard; the function's return type becomes
   `boolean`; an unknown `p` → error `TYPE_GUARD_PARAMETER_UNKNOWN` (param: name) at `p`.
8. Then `{` (**fatal** `OPENING_CURLY_BRACKET_EXPECTED`, token after). The body is parsed by the
   main statement loop until its `}`.
9. Functions are hoisted (§3.2) and may be called before their declaration.

### 4.10 Class declarations (v2+)

```
ClassDecl   ::= 'class' Ident [ TypeParams ] [ 'extends' Ident ] '{' Member* '}'
Member      ::= Annotation* ( Access ( 'constructor' Ctor | 'static' StaticTail | 'final' Plain | Plain )
                            | 'static' StaticTail | 'final' Plain | 'constructor' Ctor | Plain )
Access      ::= 'public' | 'private' | 'protected'
StaticTail  ::= 'final' Plain | Plain
Plain       ::= [ Type ] Ident ( '=' Expr | MethodRest | ε ) [';']
MethodRest  ::= '(' MParams ')' [ ARROW Ident 'is' Type ] '{' Statement* '}'      (* guard: v5 *)
Ctor        ::= '(' MParams ')' '{' Statement* '}'
MParams     ::= ( [ '@' ] [ Type ] Ident [ '=' Expr ] [','] )*
```

(`WordCompiler.java:2074-2353`)

1. Recognised only in v2+ and only when the current block is the main block; elsewhere `class`
   starts an expression (§6.2) (**Open:** the resulting diagnostics are those of the
   expression path).
2. The name must be an `IDENT` (**fatal** `VAR_NAME_EXPECTED`). A reserved word (§2.4 rule 5) →
   error `VARIABLE_NAME_UNAVAILABLE`. If the first pass did not define it → error
   `UNKNOWN_VARIABLE_OR_FUNCTION` and the declaration is abandoned.
3. `extends` takes the next token as the parent name (resolved at analysis).
4. `{` required (**fatal** `OPENING_CURLY_BRACKET_EXPECTED` at the current token); the body ends at
   `}` (end of file first → **fatal** `END_OF_CLASS_EXPECTED`).
5. Modifiers are matched by **text** in the fixed order access → `static` → `final`; any other
   order makes the misplaced modifier the member name and fails with `VARIABLE_NAME_EXPECTED`.
   Defaults: public, instance, non-final. `final` works in v2 although it is only a keyword from
   v3. **Quirk:** in v2, uppercase `PUBLIC` etc. are keyword tokens whose text does not match and
   are rejected as names.
6. Member name: a member is a method named `string` when the tokens are `string (` (no return
   type is parsed then). Otherwise an optional type, then the name, which must be an `IDENT` →
   else error `VARIABLE_NAME_EXPECTED` (param: text) at it (recoverable; the member is skipped,
   the token consumed). Names `super`/`class` or reserved words → error
   `VARIABLE_NAME_UNAVAILABLE` (param: name). An instance field (not a method, not `static`)
   named by a Java keyword or reserved literal (`assert`, `strictfp`, `_`, `int`, …, as
   `SourceVersion.isKeyword`) → error `VARIABLE_NAME_UNAVAILABLE` (it would be a Java field of
   that name). `class A { or(x) {…} }` →
   `VARIABLE_NAME_EXPECTED` (because `or` is `||`).
7. After the name: `=` → field with initialiser (statement expression); `(` → method; anything
   else → field without initialiser. Fields: `addField`/`addStaticField` (duplicates checked
   there, §9). The member type defaults to `any`.
8. Methods/constructors: parameters as in rule MParams — `@` is accepted *before* the type and
   always warns `REFERENCE_DEPRECATED`; a non-`IDENT` name → error `PARAMETER_NAME_EXPECTED`
   (the token is still used); `)` missing → error `PARENTHESIS_EXPECTED_AFTER_PARAMETERS`.
   v5: `-> p is T` guard; in v5 an ARROW not followed by `Ident is` → error `TYPE_EXPECTED`.
   In v1–4 there is no `->` return-type syntax on methods (the return type is the prefix type).
9. Two constructors with the same parameter count → **fatal** `CONSTRUCTOR_ALREADY_EXISTS`,
   reported at the token after `)` (`WordCompiler.java:2320-2322`,
   `instruction/ClassDeclarationInstruction.java:380-385`). (The equivalent check for methods
   never fires; duplicate methods are reported by `addMethod`, §9.)
10. `{` required (**fatal** `OPENING_CURLY_BRACKET_EXPECTED`, token after). Body parsed until its
    `}`.
11. Methods have no `function` keyword. The constructor is spelled `constructor(…)`.

### 4.11 `include` (v1–4)

```
Include ::= 'include' '(' STRING_LIT ')'
```

1. Only in the main block → else **fatal** `INCLUDE_ONLY_IN_MAIN_BLOCK` at the token after
   `include` (`WordCompiler.java:990-1011`).
2. `(` required (**fatal** `OPENING_PARENTHESIS_EXPECTED`, token after); a `STRING_LIT` required
   (**fatal** `AI_NAME_EXPECTED` at the token); unknown file → error `AI_NOT_EXISTING` (param:
   path without quotes) spanning `include` … token after the string; `)` required (**fatal**
   `CLOSING_PARENTHESIS_EXPECTED`, token after). No trailing `;` is consumed here (a following `;`
   is an empty statement).
3. v5: error `INCLUDE_REMOVED_IN_V5` at the keyword, argument skipped.
4. Semantics: §7.9. A lone source (a snippet compiled without a folder) has no file to include:
   every `include`, and in v5 every `import … from "path"` (at the path), is `AI_NOT_EXISTING`.

### 4.12 Annotations (v4+)

```
Annotated ::= ( '@' Ident [ AnnArgs ] )+ ( VarDecl | FunctionDecl | GlobalDecl | ClassDecl | 'export' … )
AnnArgs   ::= '(' ( [ Ident ':' ] AnnLiteral [','] )* ')'            (* v5 test framework *)
AnnLiteral::= STRING_LIT | NUMBER | 'true' | 'false'
```

(`WordCompiler.java:1801-1999,1856-1878`)

1. At statement level, `@ Ident` starts annotations only in v4+ and only if, after the name
   (and, v5, after a parenthesised argument list of a *known* annotation), the next token is `var`,
   `function`, `global`, `class`, `@`, or (v5) `export`. Otherwise `@` is the reference operator.
2. Inside a class body (v4+), any `@ Ident` before a member is an annotation
   (`WordCompiler.java:2114-2123`).
3. Known names: `unused deprecated pure nodiscard override tailrec todo`, and v5 test
   annotations `test skip fails before after bench` (`common/Annotation.java`). Unknown (or a
   test annotation before v5) → warning `ANNOTATION_UNKNOWN` (param: name) at the name.
4. Arguments: non-literal argument → error `ANNOTATION_ARGUMENT_INVALID`; arguments on a
   non-test annotation → `ANNOTATION_ARGUMENT_INVALID`; test-annotation placement rules → v5 only
   (§10).
5. Annotations before something that is not `var`/`function`/`global`/`class` (only possible
   after `export`, or for `@a function<…>`) → warning `ANNOTATION_INVALID_CONTEXT` (param: name)
   per annotation.

---

## 5. Types (annotation syntax)

```
Type        ::= OptType ( '|' OptType )*
OptType     ::= PrimType [ '?' ]                       (* T? = T | null *)
PrimType    ::= 'void' | 'boolean' | 'any' | 'integer' | 'real' | 'string' | 'big_integer'
              | 'Class' | 'Object'
              | 'null'                                 (* not allowed as the very first token, see 2 *)
              | 'Array' [ '<' Type '>' ] | 'Set' [ '<' Type '>' ]
              | 'Map' [ '<' Type ',' Type '>' ]
              | 'Function' [ '<' [ Type ] ( ',' Type )* [ ARROW Type ] '>' ]
              | ClassName                              (* user or built-in class, §7.7 *)
              | TypeVar                                (* v5 generics *)
```

(`WordCompiler.java:1198-1375`)

1. Type names are matched by token **text**; they are identifiers, not keywords (`void` is a
   keyword in v3+ and is accepted as such). There is no `int`, `bool`, `float`, `Interval`
   *keyword* type; `Interval`, `Integer`, `Number`… are accepted because they are built-in class
   names (§7.7). In v1–2 `Function` lexes as the keyword `function` with text `Function` and is
   still accepted.
2. *first* mode (statement starts, `global`, `for` headers, lambda heads): a type may not start
   with `null`. Elsewhere (`as`, parameters, return types, inside unions) `null` is a type.
3. A type-argument list is closed by any token whose text **starts with** `>`; that whole token is
   consumed (so `>=`/`>>>=` close a list and lose their tail). Missing → error
   `CLOSING_CHEVRON_EXPECTED` at the current token, which is consumed anyway.
4. `Map<K V>` without comma → error `COMMA_EXPECTED`; a missing type where one is mandatory →
   error `TYPE_EXPECTED` at the current token. Missing element types default to `any`.
5. `Function<A, B => R>`: zero or more parameter types (the first is optional, so `Function< => R>`
   is a nullary function), then optional ARROW and return type (default `any`).
6. A type that is not recognised in a non-mandatory position simply means "no type here"; the
   parser backtracks (statement start, parameters, lambda heads, member declarations).
7. Where types may appear: local declarations (§4.2), `global` (§4.3), `for` variables (§4.5),
   function/method/lambda/anonymous-function parameters and return types (§4.9, §4.10, §6.8),
   class fields and method return types (prefix position, §4.10), `as` (§6.5), v5 `instanceof`
   type arguments (ignored), v5 type parameters and type guards.
8. Types are **not** erased: assigning to a typed variable converts the value at run time
   (`integer i = 2.5` stores 2). This matters to the analyzer only through §9.

---

## 6. Expressions

### 6.1 The expression reader

Expressions are not parsed by recursive descent but by a left-to-right reader that inserts each
operand and operator into a growing tree (`WordCompiler.java:2395-3013`,
`expression/LeekExpression.java:142-500`, `expression/LeekTernaire.java:235-368`). The reader is
in one of two states: **operand expected** or **operator expected** (the tree is "complete").

1. Before the loop the reader tries to read a lambda (§6.8). Then it loops over tokens.
2. The loop stops (without consuming) at `)`, `}`, `;`, or end of file, in either state
   (`WordCompiler.java:3031-3034`).
3. **Operator expected** — by token (`WordCompiler.java:2568-2799`):
   1. `?` adjacent to a following `[` that is not part of a ternary → optional index (§6.3).
   2. `[` → index/slice (§6.3). `(` → call. `?` `.` `IDENT` → optional member access. `.` → member
      access.
   3. `not` followed by `in` → binary `not in`. `in` → binary `in`. `as` → cast (`as` then a
      mandatory type; if the type is missing the operator is dropped after `TYPE_EXPECTED`).
   4. v4+: `?` immediately followed (adjacent) by `:` → elvis `?:` (§6.6).
   5. `instanceof` → binary `instanceof` (v5: a following `<…>` type-argument list is skipped).
   6. Other `OPERATOR` token (except `>` inside a set literal): map it to an operator (§6.5).
      A prefix-only operator (`~`, `@`) ends the expression. `:` ends the expression
      unless an incomplete ternary is open. Postfix `++`, `--`, `!` are applied (§6.3); anything
      else is a binary operator.
   7. `IDENT` with text `is` → `is` / `is not` (§6.6). Any other `IDENT` ends the expression.
   8. Anything else (`NUMBER`, `STRING_LIT`, keywords, `{`, `,`, `]`, `..`, ARROW, `∞`…) ends the
      expression.
4. **Operand expected** — by token (`WordCompiler.java:2800-2986`): the primary forms of §6.2 and
   the prefix operators of §6.4. Any other `OPERATOR` → error `OPERATOR_UNEXPECTED` at it; any
   other token (keyword, `,`, ARROW, `..`, `:`…) → error `VALUE_EXPECTED` at it. In both error
   cases the token is skipped and reading **continues** (recoverable).
5. After each handled token the reader advances one token (most forms leave the cursor on their
   last token so that this step consumes it).
6. There is **no comma operator**: a `,` always ends an expression in the operator state.
7. *List mode* (set by callers that read comma-separated items) only influences lambda detection
   (§6.8). *Set mode* makes `>` end the expression (§6.9). *Interval mode* changes how `[` is read
   after the `..` of an interval (§6.9).
8. **Result.** If the root has no operator, the result is its single operand. In v1, a lone
   `not` (prefix with no operand) is turned into a variable named `not`
   (`WordCompiler.java:2995-3001`). No operand at all → error `UNCOMPLETE_EXPRESSION` at the
   current token. Otherwise the tree is validated: any node with a missing operand or missing
   operator (including an unfinished ternary) → error `UNCOMPLETE_EXPRESSION` at the current
   token, param = textual form of the offending node (`WordCompiler.java:3002-3012`).
9. **Error recovery after an incomplete expression** (`WordCompiler.java:3015-3028`): a
   placeholder null expression is returned. The current token is consumed, except when the
   expression is a *statement expression* (declaration initialiser, `return`, field initialiser,
   expression statement), the current token is `}`, and we are inside a function, a nested block
   or a class — then the `}` is left to close its block. E.g. `if (true) { var a = }` reports
   only `UNCOMPLETE_EXPRESSION` (`test:` errors-list tests).

### 6.2 Primary expressions (operand state)

| token(s) | expression |
|---|---|
| `NUMBER`, `∞`, `π` (optionally preceded by a folded `-`, §6.4 rule 3) | number literal (§2.5); `∞` = +∞ real, `π` = π real |
| `STRING_LIT` | string literal (§2.6) |
| `true` `false` `null` | literals |
| `[` | array / map / interval literal (§6.9) |
| `]` | interval with open lower end (§6.9) |
| `<` | set literal (§6.9) |
| `{` (v2+) | object literal (§6.9) |
| `(` | parenthesised expression: inner expression, then `)` required — else **fatal** `CLOSING_PARENTHESIS_EXPECTED` at the current token |
| `IDENT` | variable reference (global if a global of that name is registered at this point, else resolved at analysis, §7) |
| `this` (v2+) | the receiver (resolved at analysis) |
| `class` (v2+) | the current class value (resolved at analysis) |
| `super` (v2+) | parent class reference; outside a class → error `KEYWORD_MUST_BE_IN_CLASS`; in a class without `extends` → error `SUPER_NOT_AVAILABLE_PARENT` (both at `super`, recoverable) |
| `function` | anonymous function (§6.8) |
| `match` (v5) | match expression (§6.10) |
| `new` (v2+), `not`, prefix operators | §6.4 |

`new` semantics (for reference): `new C` with a bare name constructs with no arguments; with any
other operand `new` is transparent (`new C(1)` evaluates the call `C(1)`, and calling a class
value constructs) (`expression/LeekExpression.java:1083-1103`).

### 6.3 Postfix forms (operator state)

```
Postfix ::= '(' Args ')'                                  (* call *)
          | '[' Index ']'  |  '?' '[' Index ']'           (* index / slice, optional index *)
          | '.' Name       |  '?' '.' Ident               (* member access, optional member *)
          | '++' | '--' | '!'                             (* post-increment, post-decrement, non-null assertion *)
Args    ::= ( Expr [','] )*
Index   ::= Expr | [Expr] ':' [Expr] [ ':' [Expr] ]      (* slices: v4+ *)
Name    ::= Ident | 'class' | 'super'
```

1. **Adjacency.** Token *b* is adjacent to *a* iff *b* starts on the line where *a* ends, at the
   column right after *a*'s last column (`WordCompiler.java:121-127`).
2. **Call** (`WordCompiler.java:2668-2682`): arguments are list-mode expressions; commas are
   **optional** separators (`f(1 2)` passes two arguments) and a trailing comma is accepted. The
   loop ends only at `)` or EOF. **Open:** an unclosed call at EOF records no parse error.
3. **Index / slice** (`WordCompiler.java:2607-2666`): after `[`:
   - `]` immediately → error `VALUE_EXPECTED` at the `]` (recoverable);
   - v4+: forms `[s]`, `[s:]`, `[s:e]`, `[s:e:k]`, `[:e]`, `[::k]`, `[:e:k]`, `[s::k]`, `[:]`;
   - v1–3: only `[s]` (a `:` after the start ends it and the `]` check fails);
   - then `]` is required → **fatal** `CLOSING_SQUARE_BRACKET_EXPECTED` at the current token
     (in interval mode the reader instead rewinds and treats the `[` as the interval's closing
     bracket).
4. **Optional index** `a?[i]`: only when the `?` is adjacent to `[` **and** scanning forward at
   bracket depth 0 (stopping at `;`, `,`, or an unmatched closer) does not find a `:` belonging to
   this `?` (nested ternary `?`/`:` pairs and `?:` are balanced; `?.` and adjacent `?[` do not
   open one) (`WordCompiler.java:140-177`). So `c?[1]:[2]` is a ternary.
5. **Member access**: after `.` the name may be an `IDENT`, `class` or `super`; otherwise error
   `VALUE_EXPECTED` at the `.` (recoverable; the next token is re-read). `?.` requires an `IDENT`.
   Note `1.foo` never reaches here (it is one `NUMBER` token, §2.5).
6. **Postfix `++`/`--`/`!`** attach to the last operand read. A `!` in the operator state is
   always the non-null assertion (`a !b` is `a!` then a new statement `b`).
7. **Attachment rule** (`expression/LeekExpression.java:219-353`): call, index and member access
   bind to the **last operand** read, looking through any prefix operators (`-a.b` = `-(a.b)`,
   `new A().b` = `new (A().b)`, `!f(x)` = `!(f(x))`), except that a node built by postfix `!` or
   by `as` is closed: `a!.b` = `(a!).b`, `x as T.f` = `(x as T).f`. Postfix `++`/`--` also bind
   to the last operand (`-a++` = `-(a++)`) and look through a postfix `!` (`a!++` = `(a++)!`).

### 6.4 Prefix operators (operand state)

| token | operator |
|---|---|
| `-` | unary minus |
| `++` / `--` | pre-increment / pre-decrement |
| `!` or `not` | logical not |
| `~` | bitwise not |
| `@` | reference (v1 semantics; v2+ warning `REFERENCE_DEPRECATED` at analysis) |
| `new` (v2+) | `new` |

1. `+` has no unary form (`OPERATOR_UNEXPECTED`).
2. A prefix operator creates a node waiting for its operand; the operand is the next primary with
   its postfix forms (§6.3 rule 7).
3. **Minus folding** (`WordCompiler.java:2801-2810,2356-2375`): in the operand state, a `-`
   whose next token is a `NUMBER`, `∞` or `π` becomes part of the literal (adjacency not
   required) — unless the literal is followed by `.`, `(`, `[` (outside interval mode, or an
   index inside an interval, §6.9), a postfix operator `++ -- !`, or `?` followed by `.` or by an
   adjacent `[`. Hence `-2 ** 2` = `(-2) ** 2` = 4 and `-12 ** 2` = 144 (`test:TestNumber.java:132,405`),
   while `-x ** 2` = `(-x) ** 2` by precedence (§6.7).
4. How far a prefix operator extends is decided by the insertion algorithm (§6.5 rule 3).

### 6.5 Binary operators and the insertion algorithm

**Operator mapping** (`expression/Operators.java:72-138`):

| text | operator | text | operator |
|---|---|---|---|
| `*` `/` `\` `%` `**` | mul, real div, integer div, mod, power | `+` `-` | add, sub |
| `<<` `>>` `>>>` | shifts (`>>`/`>>>` assembled, rule 6) | `< <= > >=` | comparisons |
| `==` `!=` `===` `!==` | equality | `instanceof`, `in`, `not in` | relational |
| `&` `^` `\|` | bitwise | `&&` (`and`) `\|\|` (`or`) `xor` | logical |
| `??` | null-coalesce | `?:` | elvis (v4+) |
| `?` `:` | ternary | `=` `+=` `-=` `*=` `/=` `\=` `%=` `**=` `<<=` `>>=` `>>>=` `&=` `\|=` `^=` `??=` | assignments |

`^=` is power-assignment in v1 and xor-assignment in v2+ (`Operators.java:131-135`).

**Priorities** (`Operators.java:146-240`): the internal priority is `4 × p` with

| p | operators |
|---|---|
| 17 | call, index (nominal) |
| 16 | `.` (nominal) |
| 15 | `as`, postfix `++`/`--`, `@`, unary `-` |
| 14 | `!`/`not`, postfix `!`, `~` |
| 13 | `new` |
| 12 | `**` |
| 11 | `*` `/` `\` `%` |
| 10 | `+` `-` |
| 9 | `<<` `>>` `>>>` |
| 8 | `<` `<=` `>` `>=` `instanceof` `in` `not in` |
| 7 | `==` `!=` `===` `!==` |
| 6 / 5 / 4 | `&` / `^` / `\|` |
| 3 | `&&` |
| 2 | `\|\|` `??` `?:` |
| 1 | `?` `:` |
| 0 | all assignments |
| none (−1, not scaled) | `xor`, pre-`++`, pre-`--`, unmapped operators |

v5 (`BITWISE_PRECEDENCE`): `&`, `^`, `|` get internal priorities 35, 34, 33 (just below shifts at
36, above comparisons at 32): `a & b == c` = `(a & b) == c` in v5 but `a & (b == c)` in v1–4.

**Insertion rule** for a binary operator *op* with internal priority *p* (`LeekExpression.java:411-500`).
Start at the root node *N*:

1. If *N*'s left child is an incomplete subtree (a complete ternary counts as incomplete here,
   `LeekTernaire.java:292-297`), recurse into it.
2. Else if *N* has no operator yet: *N* takes *op* (its current single operand becomes the left
   operand). A `?` here turns *N*'s operand into a ternary condition. Special case: `as` arriving
   when the left operand is a `!`/`~` node is inserted inside it (`!x as T` = `!(x as T)`).
3. Else let *c* be the internal priority of *N*'s operator. *op* **wraps** *N* (N becomes the left
   operand of *op*) when:
   - *N*'s operator and *op* are both plain `=` → never wraps (so `=` is right-associative);
   - *N*'s operator is `&&` or `||` and *op* is not `?:` → wraps iff `c > p` (strict: `&&`/`||`
     chains group to the right, `a || b ?? c` = `a || (b ?? c)`);
   - otherwise → wraps iff `c ≥ p` (left-associative among equals).
4. If it does not wrap: if *N*'s right operand is a leaf, *op* takes that leaf as its left operand
   (a `?` makes it a ternary condition); if the right operand is a subtree, recurse into it.
5. Prefix-operator nodes take part in rule 3 with their own priority: `x = -a * b` →
   `x = (-a) * b`; `x = !a == b` → `x = (!a) == b`. Because pre-`++`/`--` have priority −1, a
   binary operator after them sinks inside: `x = ++a + 1` parses as `x = ++(a + 1)` (then fails at
   analysis). At the root (rule 2) any prefix node is simply taken as left operand
   (`++a + 1` at statement start is `(++a) + 1`). **Quirk/Open:** untested upstream.
6. **Shift assembly** (`WordCompiler.java:2743-2777`): a `>` token followed by `>` gives `>>`;
   `>` `>` `>` gives `>>>`; `>` `>` `>=` gives `>>>=`; `>` `>=` gives `>>=`. Token adjacency is not
   checked (`a > > b` is a shift). `>>>=` written in the source is a single token.
7. **Unmapped operators** `<<<`, `<<<=`: inserted as an operator with no meaning and priority −1;
   the final result keeps only the left part (`a <<< b` evaluates to `a`, `x = a <<< b` to
   `x = a`) without any diagnostic. **Quirk/Open:** by reading only.

Consequences (all versions unless noted): `**` is **left**-associative (`2 ** 3 ** 2` = 64);
`a = b = c` right-assoc; other assignments are left-assoc among themselves and with `=`
(`a = b += c` = `(a = b) += c` → `CANT_ASSIGN_VALUE`); `a ?? b ?? c` = `(a ?? b) ?? c`;
`a ?? b || c` = `(a ?? b) || c`; `a || b ?: c` = `(a || b) ?: c`; `xor` binds loosest of all,
even looser than assignment and ternary: `a = b xor c` = `(a = b) xor c`, `a xor b ? c : d` =
`a xor (b ? c : d)`.

### 6.6 Ternary, elvis, `is`

1. Ternary `c ? a : b` (`LeekTernaire.java:235-368`): `?` has priority 1 (internal 4), so the
   condition is everything to its left with higher priority (`a || b ? x : y` = `(a||b) ? x : y`;
   `a = c ? x : y` = `a = (c ? x : y)`). The then-part runs to the matching `:`; the else-part is
   a full expression that absorbs every following operator, including assignments
   (`c ? a : b = 1` = `c ? a : (b = 1)`). Nested ternaries in either branch associate as usual
   (`a ? b : c ? d : e` = `a ? b : (c ? d : e)`).
2. A `:` in the operator state is a ternary colon only if an unfinished ternary is open;
   otherwise it ends the expression (this is how `case v:`, map `k: v`, object `k: v` and slices
   work) (`WordCompiler.java:2781`). `true ? 'a' : 'b' : 'c'` → `OPERATOR_UNEXPECTED` on the
   second `:`.
3. Elvis `a ?: b` (v4+): the `?` and `:` tokens must be adjacent; `a ? : b` is a ternary missing
   its middle (`WordCompiler.java:129-138`). In v1–3 `?:` → `OPERATOR_UNEXPECTED`.
4. `is` / `is not` (any version): in the operator state, an `IDENT` with text `is` is the `==`
   operator; if the next token has text `not`, both form `!=` (`WordCompiler.java:2786-2797`).
5. Ternary nesting deeper than 64 through branches → error `CODE_TOO_LARGE` (§9).

### 6.7 Effective precedence summary (v4)

From tightest to loosest; "L"/"R" = associativity among equal operators.

1. Postfix call `()`, index `[]`, member `.`/`?.`/`?[]` — bind to the last operand (§6.3).
2. Postfix `++ --`; `as T` (L); unary `-`, `@`.
3. `!`/`not`, `~`, postfix `!`.
4. `new`.
5. `**` (L).
6. `* / \ %` (L).
7. `+ -` (L).
8. `<< >> >>>` (L).
9. `< <= > >= instanceof in not in` (L).
10. `== != === !== is is not` (L).
11. `&` (L) — v5: between 8 and 9.
12. `^` (L) — v5 likewise.
13. `|` (L) — v5 likewise.
14. `&&` (R).
15. `||` (R), `??` (L), `?:` (L) — mixed per §6.5 rule 3.
16. `? :` (R).
17. `=` (R); compound assignments (L).
18. `xor` (L), and the quirks of §6.5 rules 5 and 7.

### 6.8 Lambdas and anonymous functions

**Anonymous function** (`WordCompiler.java:3344-3443`):

```
AnonFunction ::= 'function' '(' ( [ '@' ] [ Type ] Ident [','] )* ')' [ ARROW Type ] '{' Statement* '}'
```

1. Missing `(` → error `PARENTHESIS_EXPECTED_AFTER_FUNCTION` (the token is skipped anyway);
   `@` → warning `REFERENCE_DEPRECATED` (v2+); a parameter not starting with `IDENT` → error
   `PARAMETER_NAME_EXPECTED` (then the token is still taken as the name); no default values;
   missing `)` → error `PARENTHESIS_EXPECTED_AFTER_PARAMETERS`; ARROW then mandatory type
   (`TYPE_EXPECTED`); `{` required (**fatal** `OPENING_CURLY_BRACKET_EXPECTED`, token after).

**Arrow lambdas** (all versions; `WordCompiler.java:2407-2556`). Detection happens only at the
**start** of an expression read (never after an operator):

1. The head can start a lambda when it is `(`, ARROW, `void`, `null` or `function`, or an `IDENT`
   followed by ARROW, `,`, `IDENT`, or an operator whose text starts with `<`, `?` or `|`.
   Detection is suppressed for match patterns (v5).
2. Speculatively: consume a leading `(` (*parenthesised*), try a type (first mode), then look at
   the next three tokens t1 t2 t3. It is a lambda iff:
   a. t1 is ARROW; or
   b. (not list mode, or parenthesised) and t1 is `IDENT` and t2 is `,`; or
   c. t1 is `IDENT` and t2 is ARROW; or
   d. parenthesised and t1 `IDENT`, t2 `)`, t3 ARROW; or
   e. parenthesised, no type was read, t1 `)`, t2 ARROW.
   Otherwise rewind; the expression is read normally.
3. Parameters: until `)` or ARROW, each must start with an `IDENT` (else error
   `PARAMETER_NAME_EXPECTED`, stop); optional type (the type from step 2 for the first one),
   name, optional `,`. No `@`, no defaults.
4. If parenthesised: if the current token is already ARROW, the `(` was a grouping parenthesis
   around the whole lambda (`(x => x + 1)`) and a `)` is expected after the body; otherwise `)`
   is expected now (error `PARENTHESIS_EXPECTED_AFTER_PARAMETERS`) and skipped. Then ARROW is
   expected (error `ARROW_EXPECTED`) and skipped.
5. **Return type**: after the ARROW, a type is tried (non-first mode, so `null` counts); it is
   kept unless followed by `.`. **Quirk:** this makes `x => null` and `() => A` (A a class)
   take `null`/`A` as the *return type* and read the body from the next tokens.
6. Body: `{` → statements up to the matching `}`; otherwise one expression (read in normal mode)
   which becomes the returned value. The body extends as far as an expression can, so a lambda
   is effectively the loosest construct.
7. Accepted shapes: `x => e`, `x -> e`, `(x) => e`, `(x, y) => e`, `x, y => e` (not in list mode),
   `=> e`, `() => e`, `T x => e`, `(T x, U y) => e`, `x => T { … }`, `(x => e)`.
8. **Quirk/Open:** because detection only happens at an expression start, `a = x => x` (assigning
   to an existing variable) reads as `a = x` followed by the statement `=> x`; the same holds for
   `a = (x) => x`. The declaration forms (`var a = x => x`) and argument positions work.

### 6.9 Container and object literals

```
ArrayLit    ::= '[' ']' | '[' Expr ( [','] Expr )* [','] ']'                 (* v4+: Array; v1–3: legacy array *)
MapLit      ::= '[' ':' ']' | '[' Expr ':' Expr ( [','] Expr ':' Expr )* [','] ']'
IntervalLit ::= ( '[' | ']' ) [ Expr ] '..' [ Expr ] ( ']' | '[' )
SetLit      ::= '<' ( SetItem [','] )* '>'
SetItem     ::= Expr | Expr '..' Expr
ObjectLit   ::= '{' ( Ident ':' Expr [','] )* '}'                            (* v2+ *)
```

(`WordCompiler.java:3103-3342,2885-2923`)

1. After `[`: `:` → empty map (then `]` required, else **fatal**
   `PARENTHESIS_EXPECTED_AFTER_PARAMETERS` — sic); `]` → empty array; `..` → interval with no
   lower bound; otherwise read the first element, then `:` → map, `..` → interval, else array.
   v1–3: arrays and maps are both "legacy arrays".
2. Elements are list-mode expressions; commas are optional separators; a trailing comma is
   allowed. Before each further element, an element starting with `)`, `}` or `;` → **fatal**
   `CLOSING_SQUARE_BRACKET_EXPECTED` at it. In an array, an element followed by `:` → **fatal**
   `ASSOCIATIVE_ARRAY`; in a map, a key not followed by `:` → **fatal** `SIMPLE_ARRAY`.
   Duplicate literal keys: `MAP_DUPLICATED_KEY` (§9).
3. Intervals: the lower end is closed with `[`, open with `]`; the upper end is closed with `]`,
   open with `[`. A missing bound is infinite. After the upper bound the next token must be `]`
   or `[`; `:` → **fatal** `ASSOCIATIVE_ARRAY`, `,` → **fatal** `SIMPLE_ARRAY`, else **fatal**
   `PARENTHESIS_EXPECTED_AFTER_PARAMETERS` (sic). An interval starting with `]` and a bound needs
   `..` after it (else error `DOT_DOT_EXPECTED` at the `]`). The upper bound is read in interval
   mode: a `[` there closes the interval unless it is adjacent to the previous token and to
   the next one and opens a non-empty index whose matching `]` is followed by `]` or `[` with
   no `,`/`;`/statement keyword inside (`[t[0]..t[1]]`, `[0..t[i][`; oracle: `[[0..n[ t][0]`
   closes at `[ `, `[0..a[ 1]]` is a parse error) (`WordCompiler.java:179-209`). Closed infinite ends are an
   analysis error (`INTERVAL_INFINITE_CLOSED`, §9).
4. Sets: `<` in the operand state; elements read in set mode (a bare `>` ends an element;
   `>=` and others do not); `a..b` items are integer ranges; element starting with `)`/`}`/`;` →
   **fatal** `CLOSING_CHEVRON_EXPECTED`; missing final `>` → error `CLOSING_CHEVRON_EXPECTED`.
5. Objects (v2+): `{` in the operand state. Keys must be `IDENT` (string or number keys → error
   `VARIABLE_NAME_EXPECTED`, keywords → error `KEYWORD_UNEXPECTED`, both recoverable, at the key);
   a valid key not followed by `:` → error `UNCOMPLETE_EXPRESSION` at the token; values are
   list-mode expressions; commas optional; end of file before `}` → error
   `END_OF_SCRIPT_UNEXPECTED`.

### 6.10 `match` (v5)

```
Match  ::= 'match' '(' Expr ')' '{' ( Arm [','] )* '}'
Arm    ::= ( '_' | Expr ( ',' Expr )* ) ARROW Expr
```

`(`, `)`, `{`, ARROW are **fatal** when missing (`OPENING_PARENTHESIS_EXPECTED`,
`CLOSING_PARENTHESIS_EXPECTED`, `OPENING_CURLY_BRACKET_EXPECTED`, `ARROW_EXPECTED`); a missing
`}` → error `CLOSING_PARENTHESIS_EXPECTED` (sic) (`WordCompiler.java:3045-3101`). Patterns are
read with lambda detection suppressed.

---

## 7. Program structure and name resolution

### 7.1 Top-level program

1. The main block is the sequence of top-level statements; it runs **every turn**. Top-level
   `var`s are locals of that run; `global`s persist across turns and are initialised once (the
   first time their declaration executes); class static fields are initialised once.
2. Functions and classes may only be declared at top level (§4.9 rule 1, §4.10 rule 1).
   `global` only at top level (§4.3). `include` only at top level (§4.11).
3. `return` at top level ends the program run.

### 7.2 Phases of resolution

(reported by code reading of `bloc/MainLeekBlock.java:1494-1524`,
`instruction/LeekVariableDeclarationInstruction.java:339-350`)

1. First pass (§3.2) registers function names with parameter counts, global names, class names.
2. Second pass builds the tree. A `var` declaration with a taken name may be reported here or at
   pre-analysis (§7.6).
3. Pre-analysis registers, in this order, every class name, every function name, every global
   name in the main scope (plain map insertions: a later one overwrites an earlier one of the same
   name), then pre-analyses classes, then functions, then the main body in source order; local
   variables enter scope in source order.
4. Analysis: classes, then functions, then the main body.

Consequences:
- Functions, classes and global **names** are visible everywhere (hoisted). A global's
  initialiser still runs where it is written (`var r = x; global x = 12; return r` → null,
  `test:TestGlobals.java:46-47`).
- Top-level `var`s are visible only after their declaration and **never inside named functions
  or methods** (those are resolved before the main body): `var y = 5 function f() { return y }`
  → `UNKNOWN_VARIABLE_OR_FUNCTION`. Anonymous functions and lambdas do see enclosing locals
  declared before them.
- Closures capture variables by reference (a captured variable becomes a shared box).

### 7.3 Identifier lookup order

(`expression/LeekVariable.java:290-429`, `bloc/ClassMethodBlock.java:211-241`)

1. The block scope chain, innermost first, up to the main block (which holds functions, globals
   and classes of the program and the top-level locals declared so far).
   - Inside a method (v1–4): the outer chain first, then class members (`class`, then — in
     instance methods and constructors — `this` and instance members, then static members).
     v5 (`MEMBERS_BEFORE_OUTER_NAMES`): method locals, then class members, then the outer chain.
2. User functions.
3. v5 only: module variables, imported classes, `import * as` namespaces.
4. System constants (`PI`, …).
5. System functions redefined by the user (legacy).
6. System functions. A file-argument system function (`fileRead`) used as a value → error
   `FILE_PATH_EXPECTED` at the token.
7. Nothing found → error `UNKNOWN_VARIABLE_OR_FUNCTION` (param: name) at the token.

Notes: `this` is a name provided only by instance methods and constructors; elsewhere (including
static methods) it is unknown. Shadowing system functions/constants is allowed without
diagnostic (`var PI = 3 return PI` → 3). A reference to something annotated `@deprecated` →
warning `ANNOTATION_DEPRECATED_CALL` (param: name) at the token.

### 7.4 Scopes

1. Each braced or brace-less body (if/else/loop/case/function/method/lambda) is a scope; a
   `for` initialiser and foreach iterators belong to the loop's scope; each `switch` case body is
   its own scope; v5 bare `{}` blocks are scopes. Names end at the block's end
   (`{ var a = 1 } return a` → unknown, v5).
2. The existence test used for redeclaration walks the parent chain, except that a **named
   function** block only looks at its own parameters and locals
   (`bloc/FunctionBlock.java:515-517`). Lambdas and methods do not stop the walk, so a lambda
   cannot redeclare an outer local's name.

### 7.5 Parameters

1. Named functions: duplicate parameter name → error `PARAMETER_NAME_UNAVAILABLE` at the
   duplicate; a parameter without default after one with a default → error
   `DEFAULT_ARGUMENT_NOT_END` at that parameter (`bloc/FunctionBlock.java:398-407`).
2. Methods/constructors: duplicate → error `DUPLICATED_ARGUMENT` (param: name); default ordering
   → error `DEFAULT_ARGUMENT_NOT_END` reported at the **previous** parameter, params `[]`
   (`bloc/ClassMethodBlock.java:182-193`).
3. Anonymous functions/lambdas: duplicate → error `PARAMETER_NAME_UNAVAILABLE`
   (`bloc/AnonymousFunctionBlock.java:68-73`).
4. Parameters are not checked against globals/functions; they shadow them.

### 7.6 Name availability (redeclaration rules)

1. **Keyword test** (`WordCompiler.java:3445-3456`): §2.4 rule 5.
2. **Globals** (first pass, `WordCompiler.java:347-367,3497-3506`): a global name is unavailable
   if: (v1–2) its case-insensitive text is one of `in global var for else if break return do while
   function true false null`; (v3+) it is a keyword; a user function **declared earlier in the
   file** has that name; it is already a global (across included files); (v5) already bound in the
   module. → error `VARIABLE_NAME_UNAVAILABLE` (param: name) at the name. (`global a, a`,
   `global test global test`.)
3. **Functions**: first pass (fatal `FUNCTION_NAME_UNAVAILABLE`): v3+ keyword, a global declared
   earlier, a function declared earlier, (v5) already imported. Second pass
   (`WordCompiler.java:3478-3495`, fatal, at the token after the name): v3+ keyword, any global,
   a variable of the main scope, an earlier function (v1–4); v5 (`FUNCTION_OVERLOADING`) allows a
   same-named function (overload) but not a non-function variable.
4. **Classes**: first pass, already defined class (including built-in classes such as `Map` in v4,
   `Array`, `String`… in v3+; §7.7) → **fatal** `VARIABLE_NAME_UNAVAILABLE`. A class name is a
   variable of the main scope, so `class A {} var A = 12` and `var A = 12; class A {}` →
   `VARIABLE_NAME_UNAVAILABLE`. **Open:** no check was found for a class sharing its name with a
   function or a global (the later registration silently wins, §7.2 rule 3).
5. **Locals and foreach iterators** (`instruction/LeekVariableDeclarationInstruction.java:408-437`,
   `bloc/ForeachBlock.java:93-101`, `bloc/ForeachKeyBlock.java:85-103`): a name is taken if
   (v2+) a global or user function of that name exists anywhere in the program, or the existence
   test of §7.4 rule 2 finds it. Taken → error `VARIABLE_NAME_UNAVAILABLE` (param: name) at the
   name. v5 (`VARIABLE_SHADOWING`): a `var` may shadow a function or a global (a foreach iterator
   may not); redeclaring in the same scope, shadowing an enclosing local/parameter, or a class
   name is still an error. **Open:** for a taken foreach `var` iterator the error may be emitted
   twice in v1–4 (once by the loop, once by the declaration).
6. Foreach without `var`: the name must resolve to a local or global; if it only resolves to a
   class member → error `VARIABLE_NAME_EXPECTED`; otherwise unknown → `UNKNOWN_VARIABLE_OR_FUNCTION`
   (`bloc/ForeachBlock.java:119-130`).
7. A local named `this` → `THIS_NOT_ALLOWED_HERE` (v2+; effectively unreachable since `this` is a
   keyword token there).
8. v1–3: assigning an undeclared name inside a function implicitly declares it
   (`test:TestFunction.java:197`) **Open:** mechanism not traced.

### 7.7 Classes

1. Built-in classes registered by version (`bloc/MainLeekBlock.java:130-196`): v2+ `Class`; v3+
   `Value Null Boolean Integer Real BigInteger Number Array Interval Set String Object Function
   JSON System`; v4+ `Map`; v5+ `Math`. As types: `Integer Real Boolean Null String` = the
   primitive types, `Number` = `integer | real`, `BigInteger` = `big_integer`.
2. `extends P`: P must resolve to a class (else error `UNKNOWN_VARIABLE_OR_FUNCTION`, param P, at
   P); a cycle → error `EXTENDS_LOOP` at P (reported on the class whose parent closes the loop;
   parents are resolved in declaration order) (`instruction/ClassDeclarationInstruction.java:494-526`).
3. `super` checks: §6.2 and §9.6.

### 7.8 Control-flow placement

`break` / `continue`: §4.8. `return`: anywhere. Unreachable statements: §3.3 and §9.1.

### 7.9 `include` semantics (v1–4)

1. The path is resolved relative to the including file's folder; each file is included at most
   once per program (the root counts as already included, so self-inclusion and cycles are silent
   no-ops) (`bloc/MainLeekBlock.java:85-119,247-281`).
2. Inclusion is textual at the statement position: the included file's top-level statements run
   there, its functions/classes/globals join the single flat namespace. It is compiled at the
   root's version; its own pragmas are ignored; strict mode is the root's.
3. Diagnostics in included code carry the included file's location; they are copied into the
   root's list. A fatal error inside an included file is recorded as an error and the includer
   continues. **Open:** the copy appears to duplicate first-pass errors of included files and
   `AI_NOT_EXISTING` (first and second pass); exact duplication counts need the Java oracle.

---

## 8. Parse-time diagnostics

### 8.1 How diagnostics are collected and judged

1. All diagnostics go to the file's list in **emission order**; nothing sorts or de-duplicates
   them (`WordCompiler.java:3536-3545`, `IACompiler.java:308-442`).
2. A fatal parse error stops the compilation of that file at that point (no analysis of the root
   file); the diagnostics collected so far plus the fatal one are reported.
3. Inside the v5 "silent" mode (re-analysis of a monomorphised function variant) nothing is
   recorded (`WordCompiler.java:3520-3539`).
4. A program compiles iff no ERROR-level diagnostic exists; when it does not, the fight compiler
   reports **the first ERROR in list order** (`IACompiler.java:425-431`). Warnings never block.
5. Lexer diagnostics come first (lexing precedes parsing), then first-pass, second-pass and
   analysis diagnostics in that order.

### 8.2 Catalogue (lexer, pragmas, parser)

"F" = fatal, "R" = recoverable. Location "after" = the token following the offending one.

| code | lvl | F/R | condition (section) | location |
|---|---|---|---|---|
| `INVALID_CHAR` (41) | E | R | §2.9 | §2.9 |
| `STRING_NOT_CLOSED` (144) | E | R | §2.6 | §2.9 |
| `PRAGMA_DUPLICATE` (149) / `PRAGMA_INVALID_VALUE` (151) | E | R | §1.2 | §1.2 rule 3 |
| `PRAGMA_UNKNOWN` (150) | W | R | §1.2 | §1.2 rule 3 |
| `MULTIPLE_NUMERIC_SEPARATORS` (104) | E | R | `__` in a number | number token |
| `INVALID_NUMBER` (42) | E | R | §2.5 | number token |
| `VALUE_EXPECTED` (35) | E | R | unexpected token in operand state; `a[]`; keyword after `.`; v5 `${}` | that token / the `.` |
| `OPERATOR_UNEXPECTED` (34) | E | R | non-prefix operator in operand state | the operator |
| `UNCOMPLETE_EXPRESSION` (37) | E | R | §6.1 rule 8; object key without `:` | current token |
| `UNCOMPLETE_EXPRESSION` (37) | E | F | `for` increment is a bare variable | current token |
| `CLOSING_PARENTHESIS_EXPECTED` (17) | E | F | `( expr` not closed; `if/while/for/switch/do-while/match/include` | current / after |
| `CLOSING_PARENTHESIS_EXPECTED` (17) | E | R | v5 `match` without `}` | current |
| `OPENING_PARENTHESIS_EXPECTED` (3) | E | F | `if/while/for/switch/do-while/match/include/function/method` | after |
| `OPENING_PARENTHESIS_EXPECTED` (3) | E | R | first pass: function name not followed by `(` | current |
| `OPENING_CURLY_BRACKET_EXPECTED` (4) | E | F | function/method/anonymous body, `switch`, `match`, class body | after (class: current) |
| `PARENTHESIS_EXPECTED_AFTER_PARAMETERS` (7) | E | R | parameter list not closed (function, method, anon, lambda) | after/current |
| `PARENTHESIS_EXPECTED_AFTER_PARAMETERS` (7) | E | F | `[:` not followed by `]`; bad interval end (§6.9) | current |
| `PARENTHESIS_EXPECTED_AFTER_FUNCTION` (32) | E | R | `function` (anonymous) not followed by `(` | current |
| `CLOSING_SQUARE_BRACKET_EXPECTED` (18) | E | F | index without `]`; container element starts with `) } ;` | current |
| `CLOSING_CHEVRON_EXPECTED` (120) | E | R/F | type argument list; set literal (F when an element starts with `) } ;`) | current |
| `COMMA_EXPECTED` (123) | E | R | `Map<K V>` | current |
| `TYPE_EXPECTED` (121) | E | R | mandatory type missing (`as`, `->`, union member, …) | current |
| `ASSOCIATIVE_ARRAY` (31) / `SIMPLE_ARRAY` (30) | E | F | mixing array and map syntax; interval end | current |
| `DOT_DOT_EXPECTED` (143) | E | R | `]a` not followed by `..` | the `]` |
| `ARROW_EXPECTED` (110) | E | R / F | lambda without ARROW (R); match arm (F) | current |
| `PARAMETER_NAME_EXPECTED` (5) | E | R | §4.9 rule 4, §4.10 rule 8, §6.8 | current |
| `VAR_NAME_EXPECTED` (29) | E | F | `var`/typed declaration, class name, later `global` item | the token |
| `VAR_NAME_EXPECTED_AFTER_GLOBAL` (28) | E | F | first `global` name | the token |
| `VARIABLE_NAME_UNAVAILABLE` (21) | E | F | keyword used as `var`/`global` name (§4.2 rule 1); duplicate class (first pass) | the token |
| `VARIABLE_NAME_UNAVAILABLE` (21) | E | R | unavailable global (§7.6); class/member named with a keyword, `super`, `class` | the name |
| `VARIABLE_NAME_EXPECTED` (20) | E | F | `for` variable not an identifier | the token |
| `VARIABLE_NAME_EXPECTED` (20) | E | R | class member name not an identifier (param: text); object key is a string/number | the token |
| `KEYWORD_UNEXPECTED` (23) | E | R | object key is a keyword; v1–4 `export`/`import` | the token |
| `KEYWORD_UNEXPECTED` (23) | E | F | `for (x …)` followed by neither `:`, `in` nor `=` | the token after the variable |
| `KEYWORD_IN_EXPECTED` (24) | E | F | `for (k : v` not followed by `in` | after |
| `END_OF_INSTRUCTION_EXPECTED` (11) | E | F | classic `for` missing `;` | after |
| `WHILE_EXPECTED_AFTER_DO` (25) | E | F | `do` body not followed by `while` | after |
| `NO_IF_BLOCK` (26) | E | F | `else` without an open `if` | after |
| `NO_BLOC_TO_CLOSE` (9) | E | R / F | stray `}` (R); unfinished brace-less body at EOF (F) | the `}` / EOF |
| `OPEN_BLOC_REMAINING` (8) | E | F / R | braced block open at EOF (F, at EOF); `switch` without `}` (R, at `switch`) | — |
| `END_OF_CLASS_EXPECTED` (44) | E | F | EOF inside a class body | EOF |
| `END_OF_SCRIPT_UNEXPECTED` (10) | E | R | object literal not closed | current |
| `BREAK_OUT_OF_LOOP` (12) / `CONTINUE_OUT_OF_LOOP` (13) | E | R | §4.8 | keyword |
| `CASE_OR_DEFAULT_EXPECTED` (146) | E | F | §4.6 | current |
| `COLON_EXPECTED_AFTER_CASE` (147) | E | F | §4.6 | current |
| `SWITCH_DUPLICATE_DEFAULT` (160) | E | R | §4.6 | the `default` |
| `FUNCTION_ONLY_IN_MAIN_BLOCK` (19) | E | R | §4.9 | name |
| `FUNCTION_NAME_EXPECTED` (6) | E | F | §4.9 | the token |
| `FUNCTION_NAME_UNAVAILABLE` (1) | E | F | §7.6 rule 3 | after the name |
| `GLOBAL_ONLY_IN_MAIN_BLOCK` (27) | E | F | §4.3 | name |
| `INCLUDE_ONLY_IN_MAIN_BLOCK` (14) | E | F | §4.11 | after `include` |
| `AI_NAME_EXPECTED` (15) | E | F | include argument not a string | the token |
| `AI_NOT_EXISTING` (16) | E | R | included file not found (param: path) | `include` … after the string |
| `UNKNOWN_VARIABLE_OR_FUNCTION` (33) | E | R | class not registered by the first pass (§4.10) | the name |
| `CONSTRUCTOR_ALREADY_EXISTS` (43) | E | F | §4.10 rule 9 | after `)` |
| `KEYWORD_MUST_BE_IN_CLASS` (48) / `SUPER_NOT_AVAILABLE_PARENT` (49) | E | R | `super` misuse (§6.2) | `super` |
| `REFERENCE_DEPRECATED` (53) | W | R | v2+ `@` on a parameter / `for` variable (methods: all versions) | the `@` |
| `ANNOTATION_UNKNOWN` (153) | W | R | §4.12 | name |
| `ANNOTATION_INVALID_CONTEXT` (154) | W | R | §4.12 rule 5 | name |
| `ANNOTATION_ARGUMENT_INVALID` (180) | E | R | §4.12 rule 4 | name |
| `TYPE_GUARD_PARAMETER_UNKNOWN` (167) | E | R | v5 guard | the parameter token |
| `CANT_ADD_INSTRUCTION_AFTER_BREAK` (36) | E | R | §9.1 | the new instruction |
| `MAP_DUPLICATED_KEY` (97) | E (v4+) / W (v1–3) | R | §9.5 | the duplicate key |
| `INCLUDE_REMOVED_IN_V5` (165), `MODULE_VERSION_MISMATCH` (169), `TEST_MODULE_IMPORTED` (178), `PACKAGE_HEADER_MISPLACED` (176) | E | R | v5 (§10) | — |
| `TOO_MUCH_ERRORS` (137) | E | F | more than 10 000 diagnostics | EOF |
| `AI_TIMEOUT` (65) | E | F | parse+analysis longer than 30 s | current |


---

## 9. Analysis-time diagnostics and the static type system

Analysis runs only if parsing finished without a fatal error. "strict" = strict mode; "E/W" =
error/warning. "Whole expression" locations: binary = left operand start … right operand end;
prefix = operator … operand; suffix = operand … operator; call = callee start … `)`; index =
container start … `]`; member access = object start … member name; ternary = condition start …
else-branch end (`expression/LeekExpression.java:2056-2070`, `LeekFunctionCall.java:2100-2108`,
`LeekArrayAccess.java:906`, `LeekObjectAccess.java:1040`, `LeekTernaire.java:433`).

**Duplicates.** Several checks report the same problem twice (e.g. an argument-count error on the
name token *and* on the whole call). The reference does not de-duplicate; our analyzer must emit
the same sequence. They are listed in each rule. **Open:** duplicate counts are by code reading.

### 9.1 Control flow

1. `CANT_ADD_INSTRUCTION_AFTER_BREAK` (E, parse time, `bloc/AbstractLeekBlock.java:102-108`):
   adding a statement to a block whose previous statement ends the block. End codes: `return` = 1
   (`return?` = 0), `break`/`continue` = 2. A closed child block passes its end code to the parent
   (`checkEndBlock`): an ordinary block passes only 1; a v5 scope block passes 1, 2 or 3; an
   `if`/`else if` never; a final `else` passes the chain's combined code if every branch ends
   (`bloc/ConditionalBloc.java:301-319`); loops give 0; `do…while` gives 1 if its body returns
   with no `break`/`continue` aimed at it (`bloc/DoWhileBlock.java:137-139`); `switch` gives 1 if
   it has a `default` and every case ends in a return without a break
   (`bloc/SwitchBlock.java:734-744`). Location: the new statement. Examples: `return true AND
   false` (v3+: `AND` is an identifier → second statement), `continue s += i`.
2. `WHILE_EXPECTED_AFTER_DO` (E, pre-analysis, `bloc/DoWhileBlock.java:142-152`): a `do` loop
   left without condition because its body swallowed the `while` (`do while (c);`). Location: the
   `do` token.

### 9.2 Declarations

1. Typed `var`/local with initialiser (`instruction/LeekVariableDeclarationInstruction.java:367-393`):
   cast = declared.accepts(init) (§9.8). INCOMPATIBLE → `ASSIGNMENT_INCOMPATIBLE_TYPE` **E in all
   modes**; SAFE/UNSAFE_DOWNCAST → `DANGEROUS_CONVERSION_VARIABLE` W, strict only. Location: the
   initialiser. Params `[init text, init type, variable name, declared type]`. In strict mode an
   untyped `var` takes the initialiser's type.
2. Typed `global` with initialiser (`instruction/LeekGlobalDeclarationInstruction.java:211-227`):
   same as rule 1. **Quirk:** the third param is the text of the declaration's leading token,
   i.e. the literal `global`.
3. Class field / static field initialisers (`instruction/ClassDeclarationInstruction.java:582-622`):
   cast worse than UPCAST → `ASSIGNMENT_INCOMPATIBLE_TYPE` if INCOMPATIBLE else
   `DANGEROUS_CONVERSION_VARIABLE`; level E only if strict **and** INCOMPATIBLE, otherwise W (so a
   dangerous initialiser warns even when not strict). Params as rule 1 with the field name.
4. Default parameter values (`bloc/FunctionBlock.java:461-472`, also methods): INCOMPATIBLE with
   the parameter type (a literal `null` default is skipped) → `ASSIGNMENT_INCOMPATIBLE_TYPE`, **always
   W**. Location: the default. Params `[default text, default type, param name, param type]`.
5. Names: §7.5, §7.6.
6. Strict only, at the end of each block's analysis (`bloc/AbstractLeekBlock.java:556-570`):
   `UNUSED_VARIABLE` (W, param name) for a never-used local, parameter or global, and
   `UNUSED_FUNCTION` (W) for a never-used function — exempt: names starting with `_`, `@unused`,
   host entry-point functions, v5 test entries. Classes are never reported. `@todo` on a variable →
   `ANNOTATION_TODO` (W, param name) at its token, in all modes.

### 9.3 Classes

(`instruction/ClassDeclarationInstruction.java`)

1. `DUPLICATED_CONSTRUCTOR` (E v4+, W v1–3; at the **class name**): a constructor whose arity
   range (min…max, counting defaults) overlaps an existing constructor (`:337-350`).
2. `DUPLICATED_METHOD` (at the method name, no params): an instance method named like a static
   one or vice versa → E always; same kind and overlapping arity range → E v4+, W v1–3
   (`:352-414`).
3. `FIELD_ALREADY_EXISTS` (E, param name): a field whose name is already a field or method of the
   class; a static field whose name is already a static field or static method. Not checked:
   inherited members, and a method declared after a field of the same name (`:432-451`).
4. `UNKNOWN_VARIABLE_OR_FUNCTION`, `EXTENDS_LOOP`: §7.7.
5. `PRIVATE_CONSTRUCTOR` (E strict / W; at the class name; param parent name): the class has a
   user parent whose own zero-argument constructor is private (`:640-650`).
6. For each instance method that also exists (same arity) in an ancestor: return type neither
   equal nor a covariant upcast to a non-primitive, or a shared parameter type not identical →
   `OVERRIDDEN_METHOD_DIFFERENT_TYPE` (E, params `[child signature, parent signature]`); a more
   restrictive visibility → `OVERRIDDEN_METHOD_NARROWER_VISIBILITY` (W v1–4, E v5; params
   `[name, child level, parent level]`) (`:683-728`).
7. `@override` on an instance method with no ancestor method of that name and arity →
   `ANNOTATION_OVERRIDE_NO_PARENT` (E, param name). `@todo` on a method → `ANNOTATION_TODO` (W).
8. Methods: duplicate parameters / defaults — §7.5.

### 9.4 Statements

1. `return` (`instruction/LeekReturnInstruction.java:81-120`): expected = the enclosing
   function's declared return type (none at top level → no check; lambdas default `any`;
   constructors `void`; a bare `return` returns `void`; for `return? e`, null is removed from e's
   type except for `big_integer` returns). INCOMPATIBLE → `INCOMPATIBLE_TYPE` (E strict, W
   otherwise); downcast → `DANGEROUS_CONVERSION` (W, strict only). Location `return` … end of
   expression. Params `[returned type, declared type]`.
2. Expression statement calling a user function marked `@nodiscard` or `@pure` →
   `ANNOTATION_NODISCARD` (W, param name) at the call (`instruction/LeekExpressionInstruction.java:141-152`).
3. Foreach (`bloc/ForeachBlock.java:119-163`, `bloc/ForeachKeyBlock.java:85-165`):
   - value form: strict and the container type is not iterable (and neither is its narrowed type)
     → `MAY_NOT_BE_ITERABLE` (W, params `[expr text, type]`, at the container); else, if the type
     can never be iterable → `NOT_ITERABLE` (param type; level E strict / W, but the strict branch
     is unreachable here → effectively W);
   - key/value form: `NOT_ITERABLE` (E strict / W) and then, strict only, `MAY_NOT_BE_ITERABLE`
     (both can fire);
   - element type incompatible with the iterator variable's type → `INCOMPATIBLE_TYPE` (W, params
     `[element type, variable type]`; value form: at the iterator, for any iterator; key/value form:
     only for declared iterators, at the declaration; key: key type vs variable type).

### 9.5 Expressions

**Assignments and increments** (`expression/LeekExpression.java:1480-1673`):

1. `CANNOT_REDEFINE_FUNCTION` (E, whole expression, pre-analysis): any assignment or `++`/`--`
   whose target (ignoring a trailing `!`) is a user or system function name — except plain `=` in
   v1–3 (legal redefinition).
2. Assignment targets (all assignment operators; a trailing `!` on the target is ignored):
   final member via `o.f`/`this.f`/`A.S` → `CANNOT_ASSIGN_FINAL_FIELD` if it is static or the code
   is not inside a constructor; bare final static field → same, always; bare final instance field
   → same unless inside a constructor. Not an l-value → `CANT_ASSIGN_VALUE`. All E, whole
   expression, no params. L-values: variables (not class names, `this`, `class`, `super`, system
   constants), index expressions (not `a?[i]`), member accesses (not `?.`, namespace members, static
   method references), and `e!` when `e` is an l-value.
3. `++`/`--`: final operand → `CANNOT_ASSIGN_FINAL_FIELD` (member access or bare static field) or
   `CANNOT_ASSIGN_FINAL_VALUE` (other, e.g. bare final instance field, no constructor
   exemption); not an l-value → `CANT_ASSIGN_VALUE`; `(integer|real).accepts(type)` INCOMPATIBLE →
   `UNARY_OPERATOR_INCOMPATIBLE_TYPE` (E strict / W; params `[op, operand text, operand type]`).
4. Type check for `= += -= *= /= **= ??=` only: target type = declared type (variable or field),
   value type = rhs (`=`), the operator's result type (§9.9) for compound forms, `target | rhs`
   for `??=`. INCOMPATIBLE → `ASSIGNMENT_INCOMPATIBLE_TYPE` (E strict / W); strict and downcast →
   `DANGEROUS_CONVERSION_VARIABLE` (W). Params `[rhs text, value type, target text, target type]`,
   whole expression. For `=` the cast may be softened by narrowing (e.g. `m[k]` guarded by
   `mapContainsKey`). A global declared without a type is not a checked target (strict mode
   still gives its slot the initialiser's type at run time). An assignment already refused for
   its target (`CANNOT_REDEFINE_FUNCTION`, `CANNOT_ASSIGN_FINAL_FIELD`, `CANT_ASSIGN_VALUE`) is
   still checked against the target's type for `=` (W) (oracle).
5. `REFERENCE_DEPRECATED` (W, v2+, at `@`): unary `@`. `TRIPLE_EQUALS_DEPRECATED` (W, v4+, at the
   operator): `===`/`!==`.

**Operators**:

6. `as T` (`:1676-1696`): `T.accepts(type(e))` EQUALS → `USELESS_CAST` (W, params `[e, T]`);
   INCOMPATIBLE → `IMPOSSIBLE_CAST_VALUES` (E, params `[e, type(e), T]`). Whole expression.
7. Comparisons (`:1699-1710`): `==` (v4+) and `===` (all) with `type1.accepts(type2)` INCOMPATIBLE
   → `COMPARISON_ALWAYS_FALSE` (W); `!=` (v4+) and `!==` (all) → `COMPARISON_ALWAYS_TRUE` (W).
   Asymmetric (left accepts right). Params `[type1, type2]`. Note `x == null` with `x: integer`
   warns.
8. `UNKNOWN_OPERATOR` (W, params `[op, type1, type2]`): operators `- * / ** % & | ^ << >> >>> < >
   <= >=` when an operand type is castable neither to `real` nor to `boolean` (string, arrays,
   objects, null, classes, functions). Not for `+ \ xor && ||` or unary operators.
9. `USELESS_NON_NULL_ASSERTION` (W, params `[x, type]`): postfix `x!` where `x`'s type cannot be
   null.
10. No compile-time division-by-zero check exists.

**Indexing** (`expression/LeekArrayAccess.java:171-244`):

11. Strict and the container type is not entirely indexable (and its narrowed type is not
    either) → `MAY_NOT_BE_INDEXABLE` (W); otherwise if no member type is indexable →
    `NOT_INDEXABLE` (W; the E-in-strict branch is unreachable). At the container, params
    `[text, type]`. Indexable: string, Array, Map, Object, class instances, class values (Set
    and Interval are not); `any` counts as possibly not indexable in strict mode (`any a = [1];
    a[0]` warns, oracle).
12. Key (or slice start only) vs container key type (Array/string/Interval → integer, Map → K,
    Object/instances/classes → string, any → any, others → none): INCOMPATIBLE →
    `INCOMPATIBLE_TYPE` (W, all modes); strict and UNSAFE_DOWNCAST → `DANGEROUS_CONVERSION` (W).
    Params `[key type, expected key type]`, at the key. A non-indexable container therefore also
    yields `INCOMPATIBLE_TYPE`.

**Member access** (`expression/LeekObjectAccess.java:131-345`):

13. Class-instance receiver (or `super`): missing member → `CLASS_MEMBER_DOES_NOT_EXIST` (E strict
    / W; at the member token; params `[member, object text, class name]`) — and the generic check
    of rule 15 reports it a second time; a field not accessible → `PRIVATE_FIELD` /
    `PROTECTED_FIELD` (E; whole access; params `[receiver's static class, field]`). Access rule:
    allowed from the declaring class or one of its ancestors; from a descendant only `private` is
    refused; from elsewhere `protected` and `private` are refused.
14. Class-value receiver (`A.s`, `class.s`): look up static members, then members of the built-in
    `Class` class (`name super fields staticFields methods staticMethods`), then instance methods
    up the chain; none → `CLASS_STATIC_MEMBER_DOES_NOT_EXIST` (E; member token; params
    `[class, member]`). Static field visibility when not called: same class or public allowed;
    descendant: private refused; elsewhere protected/private refused → `PRIVATE_STATIC_FIELD` /
    `PROTECTED_STATIC_FIELD` (E if strict or v5, else W; whole access; params `[class, field]`).
15. Generic member check: member type of the receiver type — class: the member or *error*;
    `Object`: any; `any`: *warning*; other base types (null, numbers, string…): *error*; unions:
    union. *Error* → `CLASS_MEMBER_DOES_NOT_EXIST` (E strict / W); *warning* in strict →
    `FIELD_MAY_NOT_EXIST` (W). Member token; params `[member, object text, object type]`. (v5:
    built-in methods on typed receivers are accepted.)
16. `o?.f` / `a?[i]` add `| null` to the result and are not l-values.

**Calls** (`expression/LeekFunctionCall.java:1189-1902`):

17. Callee type: strict and not entirely callable → `MAY_NOT_BE_CALLABLE` (W); else if never
    callable → `NOT_CALLABLE` (W in practice). At the callee, params `[text, type]`. Callable:
    function types, class values, any.
18. Unqualified method call inside a class: no overload with that arity → falls back to a system
    function of that name and arity if one exists, else `INVALID_PARAMETER_COUNT` (E, name
    token); private method of another class → `PRIVATE_METHOD` (static: `PRIVATE_STATIC_METHOD`)
    (E, name token, params `[declaring class, name]`).
19. User function: argument count outside [min, max] → `INVALID_PARAMETER_COUNT` (E, name token).
    v5 overloads: best candidate by distance; ties below the incompatible threshold →
    `AMBIGUOUS_OVERLOAD` (E, name token, param name). Arguments typed as a union of numbers
    without null (`integer | real`, `integer | big_integer`, e.g. `x \ 2` on `any`) are split
    (LeekScript `6c8fa5b`, TestOverloading): each combination of their members (at most 9) picks its
    overload; when they all pick one (no tie, none incompatible), the call dispatches at run time
    on the arguments' actual kinds (first matching combination, else the first one), and is typed
    the union of the picked overloads' return types; the static rule applies otherwise.
20. System function (`:1700-1750`): version above its max → `REMOVED_FUNCTION_REPLACEMENT`
    `[maxVersion, version, replacement]` or `REMOVED_FUNCTION` `[maxVersion, version]` (E); below
    its min → `FUNCTION_NOT_AVAILABLE` `[minVersion, version]` (E); v3+ and arity out of range →
    `INVALID_PARAMETER_COUNT` (E); `fileRead` with a path that cannot be a string → `FILE_PATH_EXPECTED`
    (a computed string path is read at run time, LeekScript `bcc97d9`), a literal
    missing file → `FILE_NOT_FOUND`, too large → `FILE_TOO_LARGE` (E). All at the name token.
21. Argument types against overload versions of the same arity (`:1809-1902`): per argument,
    INCOMPATIBLE → `WRONG_ARGUMENT_TYPE` (E strict / W; at the argument; params `[1-based index,
    arg text, arg type, param type]`), emitted only for the first version with minimal distance
    (distances: UPCAST 1, SAFE_DOWNCAST 100, UNSAFE_DOWNCAST 1000, INCOMPATIBLE 10000, total capped at
    1000).
22. Class call / `new` (`:1391-1453`): no instantiable constructor of that arity (built-in
    `Function Class JSON System Value` are not instantiable) → `UNKNOWN_CONSTRUCTOR`; private
    constructor from another class → `PRIVATE_CONSTRUCTOR`; protected from a non-descendant →
    `PROTECTED_CONSTRUCTOR` (all E, class name token, param class). `super(…)` in a static method →
    `SUPER_NOT_AVAILABLE_PARENT` (E); outside a constructor → same code (W); then the parent's
    constructor checks.
23. `o.m(…)` on instances: private/protected method → `PRIVATE_METHOD`/`PROTECTED_METHOD` (E,
    member token, params `[declaring class, method]`); `super.m()` unresolved →
    `INVALID_PARAMETER_COUNT` (name exists) or `UNKNOWN_METHOD` `[parent, method]`. Static calls
    `A.m()`: `PRIVATE_STATIC_METHOD`/`PROTECTED_STATIC_METHOD` (params `[receiver class, method]`;
    the private test compares with the receiver class, not the declaring class), calling a static
    field → `PRIVATE_STATIC_FIELD`/`PROTECTED_STATIC_FIELD`, nothing → `CLASS_STATIC_MEMBER_DOES_NOT_EXIST`
    (duplicates the access error).
24. Final generic checks on every call not handled above (`:1634-1671`): arity outside the
    callee type's range → `INVALID_PARAMETER_COUNT` on the whole call (E for method calls or
    strict, else W) — duplicates rule 19/20; argument cast `acceptsArguments` worse than UPCAST and
    (INCOMPATIBLE or strict) → `INCOMPATIBLE_TYPE` if INCOMPATIBLE else `DANGEROUS_CONVERSION`;
    level E only if INCOMPATIBLE and (instance-method call or strict), else W; whole call; params
    `["(argtypes)", "(paramtypes)"]` (system functions render the second as `"()"`).

**Literals and misc**:

25. `MAP_DUPLICATED_KEY` (parse time, at the duplicate key, no params): two keys that are equal
    string/number/boolean/big-integer literals (numbers must have the same type: `1` ≠ `1.0`).
    v4+ map literal: E, first duplicate only; v1–3 key/value array: W, every earlier equal key.
26. `INTERVAL_INFINITE_CLOSED` (E, whole interval, param bound text or `"∞"`): a closed end with an
    infinite (literal ±∞, `-∞`, `1e999`) or absent bound, unless the literal is `[..]`; each side
    reported separately.
27. `CODE_TOO_LARGE` (E, param `""`): ternary nesting through branches reaching depth 65
    (`LeekTernaire.java:410-421`).
28. `ANNOTATION_DEPRECATED_CALL`, `UNKNOWN_VARIABLE_OR_FUNCTION`, `FILE_PATH_EXPECTED`: §7.3.
29. v5 only: `ANNOTATION_TAILREC_NOT_TAIL` (E, `@tailrec` self-call not in tail position),
    `SYMBOL_NOT_EXPORTED` (E), test-framework errors (`TEST_FUNCTION_WITH_PARAMETERS`,
    `ANNOTATION_INVALID_CONTEXT` as E), package errors (§10).

### 9.6 Annotations summary

`@deprecated` (references warn), `@nodiscard`/`@pure` (discarded result warns), `@unused` (no
unused warning), `@override` (must override), `@todo` (warns), `@tailrec` (checked in v5 only),
v5 test annotations. Unknown → `ANNOTATION_UNKNOWN`.

`@pure` (v4+, LeekScript `87f304f`, recorded only when the program has a `@pure` function): each
side effect of a `@pure` function's own body is a warning `ANNOTATION_NOT_PURE` at the whole
expression — an assignment or increment of a global, a field, a static field, `this`, a variable
captured from an enclosing function, or of the value of a parameter (`p[i] = …`, `p.f = …`; param:
the variable's name); a call of `debug`/`debugW`/`debugE`/`debugC`, or of a library mutator
(`push`, `pushAll`, `pop`, `shift`, `unshift`, `insert`, `remove`, `removeElement`, `removeKey`,
`fill`, `sort`, `shuffle`, `reverse`, `arrayClear`, `arrayRemoveAll`, `assocSort`, `assocReverse`,
`keySort`, the `map*` mutators, `setPut`, `setPutAll`, `setRemove`, `setClear`, and their v5 method
forms on typed containers) whose first argument or receiver is such outside state (param: the name
called). A call of a user function that is impure — directly or through its own calls, resolved
after the whole program — is reported at the call (param: the callee's name). Lambdas are their own
functions.

### 9.7 Built-in types

Types (`common/Type.java:22-60`): `void`, `any`, `null`, `boolean`, `integer`, `real`, `string`,
`big_integer`, `Object`, function types, class values (`Class<?>`), class instances, `Array<T>`,
`Map<K,V>`, `Set<T>`, `Interval<T>`, unions, v5 type variables and generic instances; internal
sentinels *error*/*warning* for member lookup. Display forms used in params: `Array`,
`Array<empty>`, `Array<T>`, `Map<K, V>`, `Function<A, B => R>`, `Class<A>`, `T?` for a two-member
union with null, otherwise `A | B | C` **in hash-set order** (unspecified, **Open**:
`common/CompoundType.java:22-31,302-309`).

### 9.8 Compatibility (`accepts`)

`target.accepts(source)` ∈ EQUALS < UPCAST < SAFE_DOWNCAST < UNSAFE_DOWNCAST < INCOMPATIBLE
(`common/Type.java:62-175`):

1. Same type → EQUALS. Target `any` → UPCAST (even from null). Source `any` → UNSAFE_DOWNCAST.
2. Numbers: integer→real UPCAST; real→integer SAFE_DOWNCAST; big_integer→integer SAFE_DOWNCAST;
   integer→big_integer UPCAST; real↔big_integer SAFE_DOWNCAST. Everything else between distinct
   base types (null into non-null, boolean↔number, void, Object↔class instances…) → INCOMPATIBLE.
3. Union source, non-union target: per-member casts; if some are INCOMPATIBLE and some not →
   UNSAFE_DOWNCAST, else the worst (`T?` → `T` is UNSAFE_DOWNCAST).
4. Union target (`common/CompoundType.java:35-67`): non-union source → best member cast, but EQUALS
   against a strict superset becomes UPCAST (`T` → `T?` is UPCAST); union source → for each source
   member its best target member, then the worst; INCOMPATIBLE with some member fitting →
   UNSAFE_DOWNCAST.
5. `Array<T>`, `Set<T>`: empty source or target element → UPCAST; else the element cast, with
   anything ≥ SAFE_DOWNCAST (including INCOMPATIBLE) capped to UNSAFE_DOWNCAST. `Map<K,V>`: empty
   source → UPCAST; else the worse of key/value casts, capped the same way. `Interval<T>`: element
   cast, capped (`ArrayType.java:15-25`, `SetType.java`, `MapType.java:17-29`, `IntervalType.java:21-29`).
   v5 strict: `STRICT_CONTAINER_ELEMENTS` turns such a capped UNSAFE_DOWNCAST with incompatible
   elements into INCOMPATIBLE.
6. Class instances: same EQUALS, subclass→superclass UPCAST, reverse UNSAFE_DOWNCAST, unrelated
   INCOMPATIBLE. Class values: same EQUALS, any other class value UPCAST.
7. Function types (`FunctionType.java:87-112`): source with fewer parameters than the target's
   minimum → INCOMPATIBLE; else worst of return cast and shared-parameter casts (covariant). The
   plain `Function` type has arity 0…0 (**Open:** consequences for calls through it).
8. `castableFrom` = "not INCOMPATIBLE".

### 9.9 Operator result types

(`expression/LeekExpression.java:1730-1818`, `common/Type.java:514-646`; distribute over unions)

- `+`: big_integer if one side is big_integer and the other number/boolean/null; integer if both
  in {integer, boolean, null}; real if both in {number, boolean, null}; else string if either is
  string; Array+Array → Array of the union; Array+x → Array<elem|x>; Set+Set, Set+x similarly;
  Map+Map → Map<K1|K2, V1|V2>; else any.
- `-`, `*`, `%`: numeric part of the same rules, else any. `/`: real (v2+), any (v1). `**`: any.
- `\`, `&`, `|`, `^`: big_integer if either (null removed) is big_integer; `integer | big_integer`
  for mixed unions; else integer. Shifts follow the left operand; `~` its operand.
- boolean: `! == != === !== < <= > >= && || xor instanceof in not in`.
- `??`: left if it cannot be null; right if left is exactly null; `(left − null) | right` for a
  union; else `left | right`. `??=`: left type. `?:`: any.
- `=`: left (declared) type, minus null if the right side cannot be null; non-strict array-element
  target adds `| null`. `+= -= *= **=`: the corresponding operation; other compound assignments: any.
- Unary `-`, `++`, `--`: operand type. `x!`: operand without null. `new X`: instance type of a known
  class, else any. `e as T`: T. `@x`: any. Ternary: union of branches (void → null).
- Index results: `Array<T>` → `T` (strict) / `T?` (non-strict); `Map<K,V>` → `V?`; string →
  string; `any`/`Object` → any; class instance with a literal string key → that member type.
  As an assignment target a map entry is `V?` (`m[k] = null` is accepted), an element of an
  empty array literal `void`, an entry of an empty map literal `null`; reading an entry of an
  empty map literal gives `null`, and its keys are checked against `void` (`INCOMPATIBLE_TYPE`).
  The empty map literal displays as `Map<empty>`.
- Literals: array → `Array<union of elements>` (`Array<empty>` if empty); map, set likewise; `{}`
  → Object; numbers integer/real; `L` literals big_integer; intervals: `[..]` → `Interval<empty>`,
  a real or infinite/absent bound → `Interval<real>`, an integer bound → `Interval<integer>`.

### 9.10 Flow narrowing

(`NarrowingInfo.java`, oracle.) A condition refines the static type of some expressions where
it is known to hold: in the `then` branch (true), the `else` branch (false), the right operand
of `&&` (left true) and `||` (left false), ternary branches, a `while` body, and — after
`if (c) exit` with no `else`, `exit` being a final `return`, `break` or `continue` — the rest of
the enclosing block (false; symmetrically after `if (c) … else exit`).

1. Narrowable expressions: a variable, `this.f` (or a bare field name in a class), `x.f` with `x`
   a variable, and a map entry `m[k]`.
2. `e != null` / `e !== null` / `e is not null` (and the operands swapped): `e` loses `null`
   when true; `==`, `===`, `is`: when false. `e instanceof C` (C a user class): `e` is `C` when
   true. `!c` swaps; `a && b` keeps the true narrowings of both, `a || b` the false ones.
3. `mapContainsKey(m, k)` (v5 `m.containsKey(k)`): `m[k]` takes the map's value type `V` (keeping
   a nullable `V` nullable) when true, provided that, over the whole program, `m` is a variable
   never reassigned whose every use keeps its entries (`m[…]`, iteration, `mapContainsKey
   mapContains mapGet mapSize mapIsEmpty mapKeys mapKeySet mapValues mapSearch mapMin mapMax
   mapSum mapAverage count`; not `mapRemove`, `mapClear`, an alias `var b = m`, a call argument…),
   `m` was initialised by a map literal of non-null values (literals, `new`, arithmetic,
   comparisons…) and never assigned an entry that may be null (`m[k] = <other>`, `??=`); and
   `k` is an integer or string literal or a never-reassigned variable of a primitive, string or
   big integer type. (The reference also silences the warnings of such a read when the type
   cannot be narrowed; not reproduced.)
4. Assigning a narrowed expression (or the variable it is based on) ends its narrowings.

Narrowed types feed every later check and inference: `x!` on a narrowed `x` warns
`USELESS_NON_NULL_ASSERTION`, a strict `var x = m[k]` under `mapContainsKey` is an `integer`
variable (so `x = m[j]` warns `DANGEROUS_CONVERSION_VARIABLE` and converts null to 0), members
of a `C` narrowed by `instanceof` resolve.

### 9.11 Generic inference (v5)

A type variable is `any` for every check, except two inferences (oracle): the call of a generic
function whose return type is exactly a type variable `T` has the type of the argument passed for
the first parameter declared exactly `T`; and the field `f` of a construction `[new] C(args)` of
a generic class, `f` declared exactly with a type variable `T`, has the type of the argument
passed for the constructor's first parameter declared `T` (`integer i = id('a')` and
`integer i = new Box('a').value` are `ASSIGNMENT_INCOMPATIBLE_TYPE` in strict mode). Note that
`new C(args).f` parses as `new (C(args).f)`.

---

## 10. Version 5 additions (parser-relevant summary)

All gated by `common/LanguageFeature.java` (`since = 5`); v5 is only available to allow-listed
owners.

1. Keyword `match` and the `match` expression (§6.10). Bare scope blocks (§3.3). `for coll { … }`
   with implicit `it` (§4.5). `return` ends at a line break (§4.7). Bitwise precedence (§6.5).
   Generics: `function f<T>(…)`, `class Box<T>`, type variables in types; `instanceof C<…>` ignores
   the arguments. Type guards `-> p is T`. Function overloading. String interpolation (§2.6),
   `\$` escape. Variable shadowing of functions/globals (§7.6). Class members looked up before
   outer names (§7.3).
2. Modules: `import { a, b } from "path"`, `import * as Ns from "path"`, `export { a } from
   "path"`, `export` before `function`/`class`/`global`/`var`/typed declarations, annotations
   before `export`; `from` and `as` are soft words here; `include` removed
   (`INCLUDE_REMOVED_IN_V5`). Package headers at the top of a file: `package <name>`, `depends
   <alias> from "<dir>"`, `depends test <alias> from "<dir>"` (`Package.java:238-266`); misplaced →
   `PACKAGE_HEADER_MISPLACED`. Related errors: `SYMBOL_NOT_EXPORTED`, `MODULE_VERSION_MISMATCH`,
   `TEST_MODULE_IMPORTED`, `PACKAGE_*`, `TEST_DEPENDENCY_OUTSIDE_TESTS`, and
   `VARIABLE_NAME_UNAVAILABLE`/`FUNCTION_NAME_UNAVAILABLE` for duplicate bindings in a module.
3. Test framework (`*.test.leek`): `@test @skip @fails @before @after @bench` with literal
   arguments; misuse → `TEST_ANNOTATION_OUTSIDE_TEST_MODULE`, `ANNOTATION_INVALID_CONTEXT` (E),
   `ANNOTATION_ARGUMENT_INVALID`, `TEST_FUNCTION_WITH_PARAMETERS`.
4. Analysis: `@tailrec` checked, OO standard library on typed receivers, strict container element
   checks, static-field visibility errors, override visibility errors.

## 11. Version-gated parsing summary (v1 → v4)

| feature | v1 | v2 | v3 | v4 |
|---|---|---|---|---|
| keyword case-insensitive | yes | yes | no | no |
| `/*/` closes a comment | yes | no | no | no |
| `.` token (member access) | no | yes | yes | yes |
| classes, `new`, `this`, `super`, `instanceof`, object literals `{}` | no | yes | yes | yes |
| reserved v3 words (`switch`, `final`, `const`, …) | identifiers | identifiers | keywords | keywords |
| `switch` statement | no | no | yes | yes |
| `^=` | power-assign | xor-assign | xor-assign | xor-assign |
| `[a: b]` / `[]` literal kind | legacy array | legacy array | legacy array | Map / Array |
| slices `a[s:e:k]` | no | no | no | yes |
| elvis `?:` | no | no | no | yes |
| annotations `@name` before declarations / members | no | no | no | yes |
| lone `not` is a variable | yes | no | no | no |
| string escapes `\"`, `\\` | no | yes | yes | yes |
| `@` warns `REFERENCE_DEPRECATED` | no | yes | yes | yes |
| `= ` on a function name allowed | yes | yes | yes | no (`CANNOT_REDEFINE_FUNCTION`) |
| `COMPARISON_ALWAYS_*` on `==`/`!=`, `TRIPLE_EQUALS_DEPRECATED` | no | no | no | yes |
| duplicate method/constructor arity | W | W | W | E |
| `MAP_DUPLICATED_KEY` | W | W | W | E |

Not version-gated in the parser: lambdas/arrow functions, default parameters, typed
declarations, `as`, `??`/`??=`, `?.`/`?[`, `is`/`is not`, `return?`, big-integer `L` literals,
`∞`/`π`. (Some are restricted at analysis or by runtime semantics; e.g. upstream tests exercise
lambdas and `L` literals only from v4.) Semicolons are optional in every version.

## 12. Open points

1. `var a = x, b = 2` with an ARROW later in the file (§4.2 rule 3).
2. `a = x => x` assignment of a lambda to an existing variable (§6.8 rule 8).
3. Prefix `++`/`--` as a right operand (`x = ++a + 1`) (§6.5 rule 5).
4. Unmapped `<<<`, `<<<=` silently dropping the right operand (§6.5 rule 7).
5. Unclosed call at EOF (`f(1`) with no parse error (§6.3 rule 2).
6. Duplicated diagnostics (included files, foreach iterators, call/access double reports) —
   counts to be confirmed against the Java oracle (§7.6, §7.9, §9).
7. Union type display order in diagnostic params (hash-set order) (§9.7).
8. Class name colliding with a function/global name: no diagnostic found (§7.6 rule 4).
9. `class` keyword used outside the main block: falls into expression parsing; exact diagnostics
   not traced (§4.10 rule 1).
10. v1–3 implicit declaration by assignment inside functions (§7.6 rule 8).
11. `Function` plain type arity 0…0 effect on calls (§9.8 rule 7).
