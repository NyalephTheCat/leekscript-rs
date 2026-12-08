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
