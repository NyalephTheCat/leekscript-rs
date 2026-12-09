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

## L-002 — The reference is the LeekScript commit the fight generator pins · 2026-12-09

The oracle and the conformance cases follow `87f304f`, the LeekScript commit the official fight
generator pins (the generator's oracle runs it), not an older checkout: fights graded by the
generator and snippets graded here then agree. That commit bills work the earlier one did not
(comparisons of big integers, built strings, string equality, hash-key lookups) and changes a few
semantics (operations spec §0 *(87f)* marks, semantics, syntax and stdlib notes "LeekScript
`87f304f`"). Re-pinning: `cargo xtask oracle build --commit <sha> --pin`, then re-extract the cases
and the oracle's responses.

