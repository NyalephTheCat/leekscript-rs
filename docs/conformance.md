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

At commit `0f6156d` (the one the official fight generator pins, decision L-002): 7,625 cases
(non-literal ones skipped). The output (`conformance/cases.json`) is local and never committed (decision D-004:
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
| v1 | 99.96% | 99.36% | 98.65% | 97.88% | 99.91% | 100% |
| v2 | 99.94% | 98.73% | 98.22% | 97.25% | 100% | 99.97% |
| v3 | 99.94% | 98.77% | 98.29% | 97.39% | 100% | 99.97% |
| v4 | 99.96% | 98.89% | 98.57% | 97.13% | 99.87% | 99.95% |
| v5 | 99.98% | 98.80% | 98.30% | 96.45% | 99.87% | 99.93% |

Known differences: the last bit of `pow` (and the other functions HotSpot computes with CPU
stubs, stdlib §3 "Precision"); the v1 element alias above; secondary diagnostics the official
tests do not check (pragma positions use the reference's 1-based quirk, expression parameters are
printed by the reference from its syntax tree rather than the source text, a few warnings of
analyses not modelled, e.g. the warning-silencing of present map entries); a handful of operation
counts on big-integer fields and `toFixed`, a v1 default argument holding an array literal
(`TestSharedFunctions.java:47`, 54 against 70), the depth (hence the count) of a stack overflow, and the `OUT_OF_MEMORY` point of RAM stress tests
(garbage-collector timing in the reference, semantics §9 item 4).

v5 content checks of typed container fields (measured on the Java generator 2026-12-15, probes
leekwars-tmp `lsx-ctor/p2.leek`–`p5.leek`, test `content_checks.rs`): the reference checks a
container's content where it compiles a store with the value's static type — an initialiser, or
an assignment through `this`, the implicit name or a receiver statically of the class, or
`C.s` — and only for a value typed exactly `any`; a value already of the field's type is stored
as it is; a receiver of unknown static type stores reflectively, with no check and no charge
(`[1, "b"]` accepted into `Array<integer>`). The VM does the same (the field's run-time
conversion keeps no content check). Open: v5 also infers the return types of unannotated
functions across the program and specialises unannotated parameters by argument profile
(reference `RETURN_TYPE_INFERENCE`, `PARAMETER_TYPE_INFERENCE`, upstream #43); our analysis types
such calls `any`, so a value like `f()` of an unannotated `f` is checked by us and not by the
reference (`this.arr = anyArr()`: 3 more for 3 elements).

