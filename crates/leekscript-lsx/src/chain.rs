//! Long `match` chains within the official compiler's ternary limit.
//!
//! A `match` lowered for LeekScript 4 (or on a payload enum) is a chain of ternaries, nested
//! through their `else` branches. The official compiler refuses ternaries nested deeper than
//! 64 through their branches (`CODE_TOO_LARGE`, measured on the Java generator). Past
//! [`MAX_DEPTH`] arms whose keys are all integers (enum constants, variant tags), the chain
//! becomes a balanced tree of `subject < k` tests over linear chains of at most [`LEAF`] arms:
//! the same choice, with fewer comparisons.

use leekscript_syntax::ast::*;

/// The deepest ternary nesting the official compiler accepts.
pub(crate) const MAX_DEPTH: usize = 64;
/// The arms of one linear chain in a tree.
pub(crate) const LEAF: usize = 48;

/// The tree over `arms` (each: its integer keys, its value), in order: `less(k)` builds the
/// test `subject < k`, `linear` a linear chain over some arms, ending with the value for
/// keys no arm has. A key in several arms belongs to the first.
pub(crate) fn balanced<V: Clone>(
    arms: Vec<(Vec<i64>, V)>,
    less: &impl Fn(i64) -> Expr,
    linear: &mut impl FnMut(Vec<(Vec<i64>, V)>) -> Expr,
) -> Expr {
    // First occurrences only.
    let mut seen = std::collections::HashSet::new();
    let arms: Vec<(Vec<i64>, V)> = arms
        .into_iter()
        .map(|(keys, v)| (keys.into_iter().filter(|k| seen.insert(*k)).collect(), v))
        .filter(|(keys, _): &(Vec<i64>, V)| !keys.is_empty())
        .collect();
    build(arms, less, linear)
}

fn build<V: Clone>(
    arms: Vec<(Vec<i64>, V)>,
    less: &impl Fn(i64) -> Expr,
    linear: &mut impl FnMut(Vec<(Vec<i64>, V)>) -> Expr,
) -> Expr {
    let mut keys: Vec<i64> = arms.iter().flat_map(|(k, _)| k.iter().copied()).collect();
    if arms.len() <= LEAF || keys.len() < 2 {
        return linear(arms);
    }
    keys.sort_unstable();
    let mid = keys[keys.len() / 2];
    let side = |below: bool| -> Vec<(Vec<i64>, V)> {
        arms.iter()
            .map(|(k, v)| {
                let k: Vec<i64> = k.iter().copied().filter(|&x| (x < mid) == below).collect();
                (k, v.clone())
            })
            .filter(|(k, _)| !k.is_empty())
            .collect()
    };
    let (low, high) = (side(true), side(false));
    let cond = less(mid);
    let span = cond.span;
    let low = build(low, less, linear);
    let high = build(high, less, linear);
    Expr {
        kind: ExprKind::Paren(Box::new(Expr {
            kind: ExprKind::Ternary {
                cond: Box::new(cond),
                then: Box::new(low),
                otherwise: Box::new(high),
            },
            span,
        })),
        span,
    }
}

/// The value of an integer literal pattern.
pub(crate) fn int_key(e: &Expr) -> Option<i64> {
    match &e.kind {
        ExprKind::Number(NumberLit {
            value: NumberValue::Integer(i),
            ..
        }) => Some(*i),
        ExprKind::Paren(x) => int_key(x),
        _ => None,
    }
}
