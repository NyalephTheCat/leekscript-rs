# Conformance

## Cases from the official test suite

`cargo xtask conformance --upstream <checkout>` scans the official repository's test sources and
extracts every literal case: the program, the language versions it applies to (from the case
method: `code` = all, `code_v4` = v4 only, `code_v4_` = v4 and later, `code_v1_4` = v1 to v4;
`_strict` variants use strict mode), and the expectation:

| Expectation | Meaning |
|---|---|
| `equals` | the program's printed result |
| `error` / `warning` | a diagnostic of that kind |
| `ops` | the exact operation count |
| `almost` | a number within a tolerance |

At commit `14f4d10`: 7,058 cases (847 non-literal ones skipped), 5,750 applying to v4 and
5,338 to v5. The output (`conformance/cases.json`) is local and never committed (decision D-004:
upstream material is fetched, not redistributed).

## Java oracle

`oracle/` builds the official implementation from a fetched checkout with our own small runner,
to evaluate any snippet (results, diagnostics, operation counts). It settles open points of the
specification and grades the toolchain beyond the test suite.

## Status

`cargo test -p leekscript-vm --release --test conformance -- --nocapture` runs every case at
every version it applies to and checks it the way the official harness does: v2–v5 pass 100%,
v1 misses one case (`TestReference.java:37`, a captured variable aliased to an array element;
legacy spec §10 item 7).

With `conformance/oracle.jsonl` (the oracle's responses to the same cases, generator seeded with
0), every run is also compared with the oracle beyond the expected value. Agreement (runs that
agree / runs compared), at commit time:

| version | outcome | diagnostic codes | + positions | + parameters | ops (successful runs) | log |
|---|---|---|---|---|---|---|
| v1 | 99.96% | 99.36% | 98.88% | 98.11% | 100% | 100% |
| v2 | 99.94% | 98.71% | 98.35% | 97.37% | 100% | 100% |
| v3 | 99.94% | 98.78% | 98.43% | 97.52% | 100% | 100% |
| v4 | 99.96% | 98.88% | 98.61% | 97.44% | 99.84% | 100% |
| v5 | 99.98% | 98.75% | 98.48% | 97.09% | 99.85% | 100% |

Known differences: the last bit of `pow` (and the other functions HotSpot computes with CPU
stubs, stdlib §3 "Precision"); the v1 element alias above; secondary diagnostics the official
tests do not check (pragma positions use the reference's 1-based quirk, expression parameters are
printed by the reference from its syntax tree rather than the source text, a few warnings of
analyses not modelled, e.g. the warning-silencing of present map entries); a handful of operation
counts on big-integer fields and `toFixed`, and the `OUT_OF_MEMORY` point of RAM stress tests
(garbage-collector timing in the reference, semantics §9 item 4).
