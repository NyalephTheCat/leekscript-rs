//! lsx: a LeekScript superset compiled to plain LeekScript 4 and 5 (unofficial).
//!
//! lsx sources are LeekScript with the version 5 grammar, `include` kept, and compile-time
//! meaning attached to a few annotations. [`compile()`] parses a program, rewrites the tree with
//! passes ([`visit`]) and prints one bundled file per target version ([`mod@print`]).
//!
//! | Feature | Pass |
//! |---|---|
//! | `include` bundled into one file | [`mod@compile`] |
//! | `@define` constants, `@cfg` declarations, dead branches folded | [`define`] |
//! | `@comptime` functions and globals evaluated at build time, tables as `static final` | [`comptime`] |
//! | `import` / `export` modules bundled | [`modules`] |
//! | loops over `unroll(…)` unrolled at build time | [`unroll`] |
//! | `@inline` functions expanded at their calls | [`inline`] |
//! | functions and static methods specialised for literal arguments when that folds branches | [`specialise`] |
//! | `@memo` functions and static methods: results cached per turn or fight | [`memo`] |
//! | `copy`/`equals`/`hash`/`compare`/`string` and `@record` generated | [`mod@derive`] |
//! | `@value` classes erased to their one field, methods as (inlined) functions | [`values`] |
//! | `get`/`set` accessors used as fields, `@packed` bit fields | [`properties`] |
//! | v5-only syntax lowered for a v4 output | [`lower`] |
//! | v5 enums as `static final` tables and literals in a v4 output | [`enums`] |
//! | fewer operations: inlining, null tests, compound assignments, halvings | [`opt`] |
//! | constructor field assignments as field initialisers | [`ctor`] |
//! | `clone(instance)` through the class's field initialisers | [`copy`] |
//! | repeated reads (fields, `count`, indexes) cached out of loops and across statements | [`hoist`] |
//! | constant locals and `static final` scalars propagated, arithmetic folded | [`fold`] |
//! | `match` statements with literal patterns as constant-time `switch` | [`dispatch`] |
//! | unreachable functions, classes, globals and methods removed | [`shake`] |
//! | classes with a single instance (a global) as static members | [`singleton`] |
//!
//! Design: leekwars-dev `docs/design/bloom.md` §3.

pub mod adts;
pub mod autocomptime;
pub mod autounroll;
pub mod autovalue;
pub mod bare;
pub mod blocks;
pub(crate) mod chain;
pub mod compile;
pub mod comprehensions;
pub mod comptime;
pub mod copy;
pub mod ctor;
pub mod define;
pub mod derive;
pub mod dispatch;
pub mod enums;
pub mod extensions;
pub mod fold;
pub mod forward;
pub mod generics;
pub mod hoist;
pub mod inline;
pub mod interfaces;
pub mod locals;
pub mod lower;
pub mod memo;
pub mod modules;
pub mod normalize;
pub mod notes;
pub mod operators;
pub mod opt;
pub mod patterns;
pub mod print;
pub mod profile;
pub mod properties;
pub(crate) mod query;
pub mod scalars;
pub mod shake;
pub mod singleton;
pub mod size;
pub mod specialise;
pub mod split;
pub mod structs;
pub mod tabulate;
pub mod tidy;
pub mod tuples;
pub mod types;
pub mod unroll;
pub mod values;
pub mod visit;

pub use compile::{CompileOptions, Compiled, Error, Output, OutputPart, compile};
pub use print::{LineMapping, PrintError, PrintOptions, Printed, print_expr, print_program};
