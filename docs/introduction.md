# leekscript

A LeekScript toolchain that is **host-agnostic**: it compiles and runs LeekScript against
whatever external functions a host declares (the Leek Wars fight functions are one host, in the
generator). Versions 4 and 5 from the start (project decision D-032).

Planned crates (see the [project architecture](https://nyalephthecat.github.io/leekwars-dev/repos/leekscript.html)):
syntax (lexer, parser, tree, parse diagnostics) → analysis (resolution, typing, the remaining
diagnostics, operation costs) → runtime (values, standard library, RAM) → reference interpreter
(exact operation counting) → Cranelift backend → language server, formatter, bindings.

The specification pages were written clean-room from the official implementation (which has no
licence): rules in our own words with source citations, so the code here is written from the
spec, not translated.
