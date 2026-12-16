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

The oracle and the conformance cases follow the LeekScript commit the official fight generator
pins (the generator's oracle runs it), not an older checkout — `87f304f` at first, `bcc97d9`
(generator `12d7f60`) from 2026-12-12, `0f6156d` (generator `b53ce39`) since 2026-12-16: fights
graded by the generator and snippets graded here then agree. `87f304f` bills work the earlier one did not
(comparisons of big integers, built strings, string equality, hash-key lookups) and changes a few
semantics (operations spec §0 *(87f)* marks, semantics, syntax and stdlib notes "LeekScript
`87f304f`"; the `bcc97d9` changes — big integers billed by size in 64-bit words, v5-only
corrections, `fileRead` with a computed path, `getUsedDebug`, enums — are marked "LeekScript
`bcc97d9`"; the `0f6156d` ones — string costs recalibrated on measured time, v5 `new Array(n, v)`,
v5 overloads dispatched at run time on unions of numbers, v4 boxed comparison of element calls —
*(0f6)* or "LeekScript `<commit>`"). Re-pinning: `cargo xtask oracle build --commit <sha> --pin`, then re-extract the cases
and the oracle's responses.


## L-003 — Compiled AI plugins: the JIT's code generator, a body-level C ABI · 2026-12-09

AIs compile ahead of time into shared libraries (`leekscript-aot`, `lsc compile`,
[Compiled AI plugins](plugins.md)), with the interpreter's exact results, operation counts,
RAM and logs. Choices:

* **One code generator.** The JIT's generator gains an ahead-of-time mode emitting an object
  file (`cranelift-object`); the only difference is that helper addresses and IR-node
  addresses, baked into JIT code, are read from a table passed to every body. No second
  backend to keep equivalent.
* **Body-level ABI, nothing linked in.** A plugin exports C functions (one per compiled
  body), a fixed header and a payload; it links no Rust runtime and no C library (no imports
  at all). The host keeps the `Ai` instance and runs the plugin's bodies as a `Backend`, the
  JIT's interface. This replaces the instance-level `lsai_new` / `lsai_turn` sketch of the
  project design (D-012): exact accounting needs the interpreter's calls and state, which
  would otherwise have to be linked into every plugin.
* **The IR travels in the plugin**, encoded by hand (sharing of interned constants kept,
  library functions by registry index), not the source: the interpreter fallback and the
  helpers need it, and a plugin can be distributed without its source.
* **Checked before loading.** Header, ABI and toolchain versions, helper fingerprint,
  payload checksum, target and CPU features and the manifest hash are read from the file
  (`object`) before `dlopen`; a refused file never runs. The ISA is the building host's
  native one (plugins are build artefacts, built where they run).
* **`unsafe`** (D-036): four blocks in `leekscript-aot` (open the library, look up and read
  its header, resolve body symbols), each with a `// SAFETY:` comment.

Verified like the JIT: differential conformance through plugins (v1 2,344/2,345, v2–v5 100%,
identical to the interpreter on every case), the random-program differential, and oracle
fights in the fight generator (`xtask oracle compare --plugin`).
