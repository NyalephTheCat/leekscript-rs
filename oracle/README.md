# Java oracle

Runs arbitrary LeekScript snippets through the **official** implementation
([leek-wars/leekscript](https://github.com/leek-wars/leekscript)) and reports exactly what it
produces: printed result, analysis errors and warnings, operation count, RAM, run-time error.
It is the reference our clean-room Rust implementation is checked against.

## Licence: fetch-and-patch

Upstream had no licence until 2026-12-08 and is MIT since; the project stays clean-room by
choice (D-035), so this directory holds only our own code:

| file | what |
|---|---|
| `src/oracle/OracleRunner.java` | our runner (JSON Lines in, JSON Lines out), compiled against upstream's public API |
| `upstream.lock` | upstream URL and the pinned commit |
| `deps.txt` | upstream's runtime Maven dependencies (mirrors its `build.gradle`), with SHA-256 |

Upstream sources are fetched (or copied from a local checkout) into `oracle/build/`, which is
git-ignored, and compiled there. Never commit anything from `oracle/build/`.

## Usage

```sh
cargo xtask oracle build                                   # clone the pinned commit
cargo xtask oracle build --upstream ../old/reference/leekscript   # or copy a local checkout
cargo xtask oracle build --commit <full sha> --pin         # another commit, and pin it

cargo xtask oracle eval 'return [1, 2] + [3]' --version 5 [--strict] [--max-ops N] [--seed S]
cargo xtask oracle run --input cases.jsonl --output results.jsonl [--jobs 4] [--timeout-ms 10000]
cargo xtask oracle conformance [--versions 4,5]            # agreement with conformance/cases.json
```

`run`, `eval` and `conformance` build first if nothing is built, and recompile the runner when
`src/` changed. Set `ORACLE_JAVA_OPTS` to override the JVM options (default `-Xmx2g`).

## Protocol

Request (one per line): `{"id": any, "code": "...", "version": 4, "strict": false}`, plus
optional `max_ops` (default unlimited, as in the official tests), `max_ram` (default
`AI.MAX_RAM`), `seed` (default 0: the AI's random generator, unseeded upstream, is seeded with
it so that runs drawing random numbers are reproducible), `timeout_ms`.

Response (one per line, same order):

```json
{"id": ..., "result": "<exported value>" | null,
 "errors":   [{"code": "UNKNOWN_VARIABLE_OR_FUNCTION", "line": 1, "column": 8,
               "end_line": 1, "end_column": 10, "params": ["x"]}],
 "warnings": [ ...same shape... ],
 "ops": 12 | null, "ram": 41 | null,
 "exception": "DIVISION_BY_ZERO" | null, "exception_params": [...],
 "logs": [[0, 8, "<trace>", 72, ["null", "foo"]], ...], "logged_errors": ["UNKNOWN_FIELD"]}
```

- `result` is `ai.export(value)`, the string the official tests compare with `equals`.
- Compilation failure: `result` and `ops` are null and `errors[0]` is the error compilation
  stopped on (the one the official `error()` check looks at).
- `exception`: run-time error (`LeekRunException`, or a Java throwable mapped by
  `AI.throwableToError`), `TOO_MUCH_OPERATIONS` with `max_ops`, `TIMEOUT` past the wall-clock
  limit, `BAD_REQUEST`, or `ORACLE_CRASH` (the JVM died; the driver restarts it).
- `logs` are the program's log lines (debug output, logged errors) in upstream's array format;
  `logged_errors` names the errors logged without stopping the program.

## How it works

`OracleRunner` mirrors the sequence of upstream's test harness (`TestCommon.Case.execute`),
written independently: `LeekScript.compileSnippet` with `new Options(version, strict,
useCache=false, operations=true, null, true)`, then `init`, `staticInit`, `resetCounter`,
operation and RAM limits, `runIA`, `export`. Unreleased versions (v5) are opened with
`LeekScript.setUnreleasedAccess`. Upstream's stdout prints go to stderr
(`oracle/build/work/<n>/stderr.log`); stdout carries the protocol only.

Timeouts: the runner sets the running AI's `maxOperations` to 0 so its next operation check
throws; if it is still running after 2 s (stuck in javac or native code) it answers with
`"fatal": true` and exits, and the xtask driver restarts it. Each parallel runner has its own
working directory because upstream writes generated `ai/AI_<n>.*` files relative to the cwd
(the runner deletes them after each request).

## Notes for maintainers

- No Gradle: upstream has no wrapper and none is installed. The build calls `javac --release
  <sourceCompatibility>` on `src/main/java` and downloads the jars in `deps.txt` from Maven
  Central (checked by SHA-256). The build warns when upstream's `build.gradle` gains an
  `implementation` dependency `deps.txt` does not cover: update `deps.txt` then.
- Runs with the default javac backend; upstream's `-Dleekscript.bytecode=true` backend can be
  tried via `ORACLE_JAVA_OPTS`.
- Builds are cached under `oracle/build/{upstream,classes,runner}/<commit>`; the directory is
  disposable (delete it by hand to reclaim space; failed builds leave `.tmp-*` directories).
- Operation counts after a Java throwable (e.g. `StackOverflowError`) are the real counter;
  upstream's harness reports 0 there.

## Validation (`cargo xtask oracle conformance`, upstream 14f4d10)

The oracle now pins `bcc97d9`, the LeekScript commit the official fight generator pins (decision
L-002); the table below was measured at an earlier pin (`14f4d10`).

| | equals | error | warning | ops | almost | all |
|---|---|---|---|---|---|---|
| v4 | 4849/5085 | 374/374 | 93/102 | 109/109 | 64/80 | 95.5% |
| v5 | 4398/4630 | 487/487 | 61/70 | 108/108 | 33/43 | 95.3% |

All mismatches but two come from the case extractor, not the oracle:

- 563 extracted cases sit on **commented-out** test lines (`// code(...)`), which the
  `conformance` extractor does not skip; they are stale or never-passing tests. Without them
  agreement is 5465/5467 (v4) and 5058/5058 (v5).
- The remaining 2 are `almost(3 * Math.PI / 4)`: the extractor reads the expression's first
  number (3) only.

Harness semantics the comparison reproduces: `error(Error.NONE)` means "no error"; on failure
`equals` compares against the error name (`"DIVISION_BY_ZERO"`, or `"NAME [params]"` for a
compilation error); `warning` checks the first diagnostic of a successful compilation.
