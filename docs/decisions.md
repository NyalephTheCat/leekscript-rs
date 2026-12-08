# Decisions

Local decisions. Project-wide ones (D-xxx):
[leekwars-dev decisions log](https://nyalephthecat.github.io/leekwars-dev/decisions.html) —
notably D-004 (clean-room, fetch-and-patch), D-011 (VM + Cranelift), D-014 (official
diagnostics), D-032 (v4 and v5 from the start).

## L-001 — Specification first, then implementation · 2026-12-08

The language is specified in `docs/spec/` from the official implementation's behaviour, in our
own words with citations; crates are written from the specification and graded by the
conformance cases and the Java oracle. Same approach as the fight engine, where it gave an
exact replay of every real fight.
