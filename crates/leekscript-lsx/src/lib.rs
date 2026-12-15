//! lsx: a LeekScript superset compiled to plain LeekScript 4 and 5 (unofficial).
//!
//! lsx sources are LeekScript (v5 syntax accepted) with compile-time meaning attached to a few
//! annotations; the compiler rewrites the tree with passes ([`visit`]) and prints it for each
//! target version ([`print`]). Design: leekwars-dev `docs/design/bloom.md` §3.

pub mod normalize;
pub mod print;
pub mod visit;

pub use print::{LineMapping, PrintError, PrintOptions, Printed, print_expr, print_program};
