# Operation profiles

An AI's turn is capped by its operation budget; knowing *where* the operations go is what lets
an author cut them. The interpreter can attribute every operation a run spends to the
LeekScript function and the source line that spent it: an **operation profile**. Profiling is
off by default and costs nothing then (one predictable test at each statement and call); on,
it never changes what the program does or what it is charged.

```sh
lsc run ai/main.leek --profile        # top 20 functions and lines on standard error
lsc run ai/main.leek --profile 50
lsc run ai/main.leek --profile-out profile.json   # everything, as JSON (shown by the editor)
```

The JSON file holds `root` (the project folder), `total`, `files` (names relative to `root`),
`functions` (`name`, `file` index, `line`, `calls`, `self`, `inclusive`) and `lines` (`file`
index, `line`, `function` index, `hits`, `self`, `inclusive`). The VS Code extension shows it
as a heat map and in code lenses ([Editors](editors.md#operation-costs)).

```text
profile: 109 operations
        self      %    inclusive      %    calls  function
          36  33.03           42  38.53        2  mid  (sample.leek:5)
          28  25.69          109 100.00        1  <main>  (sample.leek:15)
          27  24.77           27  24.77        6  rec  (sample.leek:14)
           7   6.42            7   6.42        7  leaf  (sample.leek:2)
           2   1.83           44  40.37        2  A.m  (sample.leek:12)
        self      %    inclusive     hits  line
          28  25.69           34        6  sample.leek:7 (mid)
          27  24.77           27        6  sample.leek:14 (rec)
```

## What is measured

The profiler watches the operation counter. Each time the running function or statement
changes (a call starts or returns, a statement starts), what the counter advanced by since the
last change is added to the function and line that were running. So every operation is
attributed exactly once, whoever charged it (the interpreter, a library function, a host
function such as a path search), and the totals of a run equal its operation count exactly.

| Measure | Meaning |
|---|---|
| **self** | operations charged while the function's own code ran: library and host functions it called included, LeekScript functions it called excluded |
| **inclusive** | operations charged from the function's entry to its exit, calls included; for recursion, only the outermost activation counts, so no operation is counted twice |
| **calls** | times the function was entered |
| line **self** / **inclusive** | the same for a source line within one function (inclusive: the line's statement with the calls it makes) |
| line **hits** | times a statement started on the line |

Conventions:

- What a call costs before the callee's body starts (argument conversions, the entry charge of
  a function or lambda) is charged at the call site: it belongs to the caller's line.
- Functions are named `name`, `Class.method` (static methods too), `Class.constructor`,
  `lambda@file:line` (where the lambda is created), `<main>` (the top-level code, globals
  included) and `<run>` (the run itself: its inclusive total is the run's total; its self
  operations are those charged outside any function, the static initialisation of classes).
  Overloads get `/arity` appended.
- Line 0 is "before the function's first statement" (an expression lambda has no statement).
- Profiling uses the interpreter: an AI with a compiling backend (JIT, plugin) runs
  interpreted while it is on, with the same results.

## Library API

```rust
use leekscript_vm::{Ai, AiOptions, CompileOptions, NoHost, compile};

let compiled = compile(source, &CompileOptions::new().name("main.leek"));
let mut ai = Ai::new(&compiled, &AiOptions::default())?;
ai.set_profiling(true);
for _ in 0..turns {
    let out = ai.run_turn(&mut host, budget);
    let p = ai.take_profile().unwrap();      // this turn's profile; counters restart
    assert_eq!(p.total, out.ops);
    total.merge(&p);                         // functions by name, lines by (function, file, line)
}
```

`leekscript_vm::profile::Profile` holds the runs profiled, their total, the file names and two
tables: `functions` (`FunctionStat`: name, kind, file and line of its first statement, calls,
self and inclusive operations) and `lines` (`LineStat`: function, file, line, hits, self and
inclusive operations). Every run (`run_turn`, `run_main`, `call`, a direct `init`) counts as
one run of `<run>`. `Profile::merge` adds profiles of the same AI (turns, fights) and returns
where each function landed, so per-run samples can be kept against the merged table.

The fight generator (`leekwars-generator`: `leekwars_ls::run_fight_profiled`) profiles chosen
entities' AIs over whole fights (turns, summons' closures, plant awakenings, hooks), and the
lab aggregates them over a suite (`lab profile`).
