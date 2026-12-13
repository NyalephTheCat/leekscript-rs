//! Operators (semantics §4) as functions, with their dynamic charges (operations §3.2).
//!
//! Each binary operator evaluates on two already-evaluated operands (left then right);
//! short-circuit operators (`&&`, `||`, `?:`, `??`) are the interpreter's business, helpers
//! for their value rules are provided ([`truthy`],
//! [`null_coalesce`]).
//!
//! Functions take `&mut dyn Host` when they may run user code or log an error, `&mut Ctx`
//! otherwise.

use std::cmp::Ordering;
use std::rc::Rc;

use num_bigint::BigInt;
use num_traits::{ToPrimitive, Zero};

use crate::bigops::{self, BigOp};
use crate::convert::{longint, real, to_big, trunc, truthy};
use crate::ctx::{Ctx, Host, log_error};
use crate::error::{ErrorCode, RuntimeError};
use crate::lstr::LStr;
use crate::numfmt::{parse_int, parse_java_double};
use crate::render::to_lstr;
use crate::value::{Array, Instance, Map, Object, ObjectField, Set, Value, Visibility};

/// Maximum native recursion depth of runtime helpers (structural equality, cloning, JSON…)
/// before the fatal `STACKOVERFLOW`.
// Spec §6.5.5 (Open): the depth is JVM-dependent; a fixed limit is chosen.
pub const MAX_NATIVE_DEPTH: usize = 2000;

fn stack_overflow() -> RuntimeError {
    RuntimeError::new(ErrorCode::Stackoverflow)
}

fn is_big(v: &Value) -> bool {
    matches!(v, Value::Big(_))
}

fn is_real(v: &Value) -> bool {
    matches!(v, Value::Real(_))
}

/// Java `Math.pow` (special cases differ from C `pow`: a NaN exponent gives NaN, `±1 ** ±∞`
/// gives NaN), see [`crate::jmath::pow`].
pub fn java_pow(x: f64, y: f64) -> f64 {
    crate::jmath::pow(x, y)
}

// ---------------------------------------------------------------------------------------------
// Arithmetic

/// `x + y` (semantics §4.1).
pub fn add(h: &mut dyn Host, x: &Value, y: &Value) -> Result<Value, RuntimeError> {
    // The common cases first (what `arith` computes for them).
    match (x, y) {
        (Value::Int(a), Value::Int(b)) => return Ok(Value::Int(a.wrapping_add(*b))),
        (Value::Real(a), Value::Real(b)) => return Ok(Value::Real(a + b)),
        _ => {}
    }
    if matches!(x, Value::Str(_)) || matches!(y, Value::Str(_)) {
        let a = to_lstr(h, x)?;
        let b = to_lstr(h, y)?;
        h.ctx().charge((a.len() + b.len()) as i64)?;
        return Ok(Value::Str(a.concat(&b)));
    }
    if matches!(x, Value::Legacy(_)) || matches!(y, Value::Legacy(_)) {
        return crate::legacy::add(h.ctx(), x, y);
    }
    let ram = h.ctx().ram.clone();
    match (x, y) {
        (Value::Array(a), Value::Array(b)) => {
            let r = Array::new(&ram)?;
            let av = a.to_vec();
            let n1 = av.len() as i64;
            r.extend(av)?;
            h.ctx().charge(1 + n1)?;
            let bv = b.to_vec();
            let n2 = bv.len() as i64;
            r.extend(bv)?;
            h.ctx().charge(1 + n2)?;
            Ok(Value::Array(r))
        }
        (Value::Array(a), _) => {
            h.ctx().charge(2 * a.len() as i64)?;
            let mut items = a.to_vec();
            items.push(y.clone());
            Ok(Value::Array(Array::from_vec(&ram, items)?))
        }
        (Value::Map(a), Value::Map(b)) => {
            h.ctx().charge(3 * (a.len() + b.len()) as i64)?;
            Ok(Value::Map(map_merge(&ram, a, b)?))
        }
        (Value::Set(a), Value::Set(b)) => {
            h.ctx().charge(2 * (a.len() + b.len()) as i64)?;
            let r = Set::from_values(&ram, a.values())?;
            for v in b.values() {
                r.insert(v)?;
            }
            Ok(Value::Set(r))
        }
        (Value::Set(a), _) => {
            h.ctx().charge(2 * a.len() as i64)?;
            let r = Set::from_values(&ram, a.values())?;
            r.insert(y.clone())?;
            Ok(Value::Set(r))
        }
        _ => arith(h.ctx(), ArithOp::Add, x, y),
    }
}

/// In-place `x += y` (`add_eq`, semantics §4.16.1; charges operations §3.2): array += array
/// appends all (`C(1 + n₂)`), array += v pushes (free), map += map inserts the absent keys
/// (`C(1 + 3n₂)`), set += set adds all (`C(1 + n₂)`), set += v adds (free); the result is the
/// same container. Any other left operand uses [`add`].
///
/// v4 uses it for non-captured locals only (other targets build a new container with `+`);
/// v5 uses it for every target.
pub fn add_assign(h: &mut dyn Host, x: &Value, y: &Value) -> Result<Value, RuntimeError> {
    match (x, y) {
        (Value::Array(a), Value::Array(b)) => {
            let items = b.to_vec();
            let n = items.len() as i64;
            a.extend(items)?;
            h.ctx().charge(1 + n)?;
            Ok(x.clone())
        }
        // Spec §4.16.1: "array += v → push v" (also for a string v).
        (Value::Array(a), _) => {
            a.push(y.clone())?;
            Ok(x.clone())
        }
        (Value::Map(a), Value::Map(b)) => {
            let entries = b.entries();
            h.ctx().charge(1 + 3 * entries.len() as i64)?;
            for (k, v) in entries {
                if !a.contains_key(&k) {
                    a.insert(k, v)?;
                }
            }
            Ok(x.clone())
        }
        (Value::Set(a), Value::Set(b)) => {
            let items = b.values();
            h.ctx().charge(1 + items.len() as i64)?;
            for v in items {
                a.insert(v)?;
            }
            Ok(x.clone())
        }
        (Value::Set(a), _) => {
            a.insert(y.clone())?;
            Ok(x.clone())
        }
        (Value::Legacy(a), _) => crate::legacy::add_assign(h.ctx(), a, y),
        _ => add(h, x, y),
    }
}

/// New map: entries of `a`, then those of `b` whose key is absent from `a`.
pub fn map_merge(ram: &crate::budget::Ram, a: &Map, b: &Map) -> Result<Rc<Map>, RuntimeError> {
    let r = Map::from_entries(ram, a.entries())?;
    // `putIfAbsent`: one billed lookup per key.
    for (k, v) in b.entries() {
        if !r.contains_key(&k) {
            r.insert_unbilled(k, v)?;
        }
    }
    Ok(r)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArithOp {
    Add,
    Sub,
    Mul,
}

fn arith(ctx: &mut Ctx, op: ArithOp, x: &Value, y: &Value) -> Result<Value, RuntimeError> {
    if is_big(x) || is_big(y) {
        let a = to_big(ctx, x)?;
        let b = to_big(ctx, y)?;
        let bop = match op {
            ArithOp::Add => BigOp::Add,
            ArithOp::Sub => BigOp::Sub,
            ArithOp::Mul => BigOp::Mul,
        };
        return bigops::binop(ctx, bop, &a, &b);
    }
    if is_real(x) || is_real(y) {
        let a = real(ctx, x)?;
        let b = real(ctx, y)?;
        return Ok(Value::Real(match op {
            ArithOp::Add => a + b,
            ArithOp::Sub => a - b,
            ArithOp::Mul => a * b,
        }));
    }
    let a = longint(ctx, x)?;
    let b = longint(ctx, y)?;
    Ok(Value::Int(match op {
        ArithOp::Add => a.wrapping_add(b),
        ArithOp::Sub => a.wrapping_sub(b),
        ArithOp::Mul => a.wrapping_mul(b),
    }))
}

/// `x - y` (semantics §4.2).
pub fn sub(ctx: &mut Ctx, x: &Value, y: &Value) -> Result<Value, RuntimeError> {
    arith(ctx, ArithOp::Sub, x, y)
}

/// `x * y` (semantics §4.2).
pub fn mul(ctx: &mut Ctx, x: &Value, y: &Value) -> Result<Value, RuntimeError> {
    arith(ctx, ArithOp::Mul, x, y)
}

/// `x / y` (semantics §4.3, v2+): always `real(x) / real(y)`.
pub fn div(ctx: &mut Ctx, x: &Value, y: &Value) -> Result<Value, RuntimeError> {
    let a = real(ctx, x)?;
    let b = real(ctx, y)?;
    Ok(Value::Real(a / b))
}

/// v1 `x / y` (legacy spec §5.4): `real(y) == 0` logs `DIVISION_BY_ZERO` and yields null.
pub fn div_v1(h: &mut dyn Host, x: &Value, y: &Value) -> Result<Value, RuntimeError> {
    let a = real(h.ctx(), x)?;
    let b = real(h.ctx(), y)?;
    if b == 0.0 {
        log_error(h, ErrorCode::DivisionByZero, &[])?;
        return Ok(Value::Null);
    }
    Ok(Value::Real(a / b))
}

/// v1 `x % y` on operands not statically integers (legacy spec §5.4): the integer path logs
/// `DIVISION_BY_ZERO` and yields null when `longint(y) == 0`.
pub fn rem_v1(h: &mut dyn Host, x: &Value, y: &Value) -> Result<Value, RuntimeError> {
    if !is_big(x) && !is_big(y) && !is_real(x) && !is_real(y) {
        let a = longint(h.ctx(), x)?;
        let b = longint(h.ctx(), y)?;
        if b == 0 {
            log_error(h, ErrorCode::DivisionByZero, &[])?;
            return Ok(Value::Null);
        }
        return Ok(Value::Int(a.wrapping_rem(b)));
    }
    rem(h.ctx(), x, y)
}

/// `x \ y` (semantics §4.4): truncating integer division; by zero is fatal.
pub fn intdiv(ctx: &mut Ctx, x: &Value, y: &Value) -> Result<Value, RuntimeError> {
    if is_big(x) || is_big(y) {
        let a = to_big(ctx, x)?;
        let b = to_big(ctx, y)?;
        return bigops::binop(ctx, BigOp::Div, &a, &b);
    }
    let a = longint(ctx, x)?;
    let b = longint(ctx, y)?;
    if b == 0 {
        return Err(RuntimeError::division_by_zero_in(ctx.v(5)));
    }
    Ok(Value::Int(a.wrapping_div(b)))
}

/// `x % y` (semantics §4.5).
pub fn rem(ctx: &mut Ctx, x: &Value, y: &Value) -> Result<Value, RuntimeError> {
    if is_big(x) || is_big(y) {
        let a = to_big(ctx, x)?;
        let b = to_big(ctx, y)?;
        return bigops::binop(ctx, BigOp::Rem, &a, &b);
    }
    if is_real(x) || is_real(y) {
        let a = real(ctx, x)?;
        let b = real(ctx, y)?;
        return Ok(Value::Real(a % b));
    }
    let a = longint(ctx, x)?;
    let b = longint(ctx, y)?;
    if b == 0 {
        return Err(RuntimeError::division_by_zero_in(ctx.v(5)));
    }
    Ok(Value::Int(a.wrapping_rem(b)))
}

/// `x ** y` (semantics §4.6).
pub fn pow(ctx: &mut Ctx, x: &Value, y: &Value) -> Result<Value, RuntimeError> {
    pow_with(ctx, x, y, true)
}

/// `x ** y`; `int_exponent`: up to v4, a big-integer power converts its exponent to int (the
/// operator does, the `pow` function does not; oracle bcc97d9).
pub fn pow_with(
    ctx: &mut Ctx,
    x: &Value,
    y: &Value,
    int_exponent: bool,
) -> Result<Value, RuntimeError> {
    if is_big(x) || is_big(y) {
        let base = to_big(ctx, x)?;
        let mut e = longint(ctx, y)?;
        if !ctx.v(5) && int_exponent {
            // Oracle (upstream c0918bf): up to v4 the exponent is converted to int.
            e = i64::from(e as i32);
        }
        if e < 0 {
            return bigops::make(ctx, BigInt::zero());
        }
        // An exponent beyond the int range becomes the largest int of the same parity: the same
        // result for -1, 0 and 1, and too large for any other base.
        let e32 = if e <= i32::MAX as i64 {
            e as u32
        } else if e % 2 == 0 {
            i32::MAX as u32 - 1
        } else {
            i32::MAX as u32
        };
        return bigops::pow(ctx, &base, e32);
    }
    if is_real(x) || is_real(y) {
        let a = real(ctx, x)?;
        let b = real(ctx, y)?;
        return Ok(Value::Real(java_pow(a, b)));
    }
    let a = longint(ctx, x)?;
    let b = longint(ctx, y)?;
    if !ctx.v(5) {
        return Ok(Value::Int(legacy_int_pow(a, b)));
    }
    Ok(Value::Int(long_pow(a, b)))
}

/// Integer power of versions 1–4 (oracle, upstream c0918bf): the double power, truncated. The
/// double is the exact power correctly rounded when it fits in 64 bits, as the JVM's `pow`
/// gives it (`7 ** 22` = 3909821048582988288, `3 ** 39` = 4052555153018976256); shared by
/// the interpreter and the compiled backends.
pub fn legacy_int_pow(x: i64, y: i64) -> i64 {
    trunc(long_pow(x, y) as f64)
}

/// Integer power (semantics §4.6): Java `Math.pow` truncated, except that a result between
/// 2^53 and 2^63 is computed exactly when it fits in 64 bits (`3 ** 39` is
/// 4052555153018976267, not the double's rounding); an overflow keeps the saturated double.
pub fn long_pow(x: i64, y: i64) -> i64 {
    let d = java_pow(x as f64, y as f64);
    if y < 0 || d.abs() < 9_007_199_254_740_992.0 || d.abs() >= 9_223_372_036_854_775_808.0 {
        return trunc(d);
    }
    let (mut result, mut base, mut e) = (1i64, x, y);
    loop {
        if e & 1 != 0 {
            match result.checked_mul(base) {
                Some(r) => result = r,
                None => return trunc(d),
            }
        }
        e >>= 1;
        if e == 0 {
            return result;
        }
        match base.checked_mul(base) {
            Some(b) => base = b,
            None => return trunc(d),
        }
    }
}

/// Unary `-x` (semantics §4.8).
pub fn neg(ctx: &mut Ctx, x: &Value) -> Result<Value, RuntimeError> {
    match x {
        Value::Int(i) => Ok(Value::Int(i.wrapping_neg())),
        Value::Real(r) => Ok(Value::Real(-r)),
        Value::Big(b) => bigops::neg(ctx, &b.value),
        other => Ok(Value::Int(longint(ctx, other)?.wrapping_neg())),
    }
}

/// `!x`.
pub fn not(x: &Value) -> Value {
    Value::Bool(!truthy(x))
}

/// `~x` (semantics §4.8).
pub fn bit_not(ctx: &mut Ctx, x: &Value) -> Result<Value, RuntimeError> {
    match x {
        Value::Big(b) => bigops::not(ctx, &b.value),
        other => Ok(Value::Int(!longint(ctx, other)?)),
    }
}

/// Bitwise and shift operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitOp {
    /// `&`
    And,
    /// `|`
    Or,
    /// `^`
    Xor,
    /// `<<`
    Shl,
    /// `>>` (arithmetic)
    Shr,
    /// `>>>` (logical; `>>` on big integers)
    UShr,
}

/// Bitwise operators and shifts (semantics §4.7).
pub fn bit_op(ctx: &mut Ctx, op: BitOp, x: &Value, y: &Value) -> Result<Value, RuntimeError> {
    if is_big(x) || is_big(y) {
        let a = to_big(ctx, x)?;
        return match op {
            BitOp::And | BitOp::Or | BitOp::Xor => {
                let b = to_big(ctx, y)?;
                let bop = match op {
                    BitOp::And => BigOp::And,
                    BitOp::Or => BigOp::Or,
                    _ => BigOp::Xor,
                };
                bigops::binop(ctx, bop, &a, &b)
            }
            BitOp::Shl | BitOp::Shr | BitOp::UShr => {
                let n = match y {
                    Value::Big(b) => crate::convert::big_to_i64_saturating(&b.value),
                    other => longint(ctx, other)?,
                };
                // Spec §2.4.4: shift counts are clamped to the i32 range.
                let n = n.clamp(i32::MIN as i64, i32::MAX as i64);
                let n = if op == BitOp::Shl { n } else { -n };
                bigops::shift_left(ctx, &a, n)
            }
        };
    }
    let a = longint(ctx, x)?;
    let b = longint(ctx, y)?;
    let s = (b & 63) as u32;
    Ok(Value::Int(match op {
        BitOp::And => a & b,
        BitOp::Or => a | b,
        BitOp::Xor => a ^ b,
        BitOp::Shl => a.wrapping_shl(s),
        BitOp::Shr => a.wrapping_shr(s),
        BitOp::UShr => ((a as u64) >> s) as i64,
    }))
}

/// `a ?? b` once both are known: `a` unless it is null.
pub fn null_coalesce(a: Value, b: Value) -> Value {
    if a.is_null() { b } else { a }
}

/// `a xor b` = `bool(a) != bool(b)`.
pub fn xor(a: &Value, b: &Value) -> Value {
    Value::Bool(truthy(a) != truthy(b))
}

// ---------------------------------------------------------------------------------------------
// Ordering comparisons

fn integer_like(v: &Value) -> Option<BigInt> {
    match v {
        Value::Int(i) => Some(BigInt::from(*i)),
        Value::Big(b) => Some(b.value.clone()),
        Value::Bool(b) => Some(BigInt::from(*b as i64)),
        _ => None,
    }
}

/// Numeric ordering used by `< <= > >=` (semantics §4.9); `None` when NaN is involved.
pub fn compare(ctx: &mut Ctx, x: &Value, y: &Value) -> Result<Option<Ordering>, RuntimeError> {
    if let (Value::Int(a), Value::Int(b)) = (x, y) {
        return Ok(Some(a.cmp(b)));
    }
    if (is_big(x) || is_big(y))
        && let (Some(a), Some(b)) = (integer_like(x), integer_like(y))
    {
        // Oracle: the non-big operand is converted to a big integer (a creation,
        // `bigops::CREATION_COST`).
        for v in [x, y] {
            if !is_big(v) {
                ctx.charge(crate::bigops::CREATION_COST)?;
            }
        }
        bigops::charge_compare(ctx, &a, &b)?;
        return Ok(Some(a.cmp(&b)));
    }
    let a = real(ctx, x)?;
    let b = real(ctx, y)?;
    Ok(a.partial_cmp(&b))
}

/// `x < y`.
pub fn lt(ctx: &mut Ctx, x: &Value, y: &Value) -> Result<bool, RuntimeError> {
    Ok(compare(ctx, x, y)? == Some(Ordering::Less))
}

/// `x <= y`.
pub fn le(ctx: &mut Ctx, x: &Value, y: &Value) -> Result<bool, RuntimeError> {
    Ok(matches!(
        compare(ctx, x, y)?,
        Some(Ordering::Less | Ordering::Equal)
    ))
}

/// `x > y`.
pub fn gt(ctx: &mut Ctx, x: &Value, y: &Value) -> Result<bool, RuntimeError> {
    Ok(compare(ctx, x, y)? == Some(Ordering::Greater))
}

/// `x >= y`.
pub fn ge(ctx: &mut Ctx, x: &Value, y: &Value) -> Result<bool, RuntimeError> {
    Ok(matches!(
        compare(ctx, x, y)?,
        Some(Ordering::Greater | Ordering::Equal)
    ))
}

// ---------------------------------------------------------------------------------------------
// Equality

/// v4+ `==` / `===` (`equals_equals`, semantics §4.10): strict equality.
pub fn strict_eq(ctx: &mut Ctx, x: &Value, y: &Value) -> Result<bool, RuntimeError> {
    strict_eq_d(ctx, x, y, 0)
}

/// v4+ `!=` / `!==`.
pub fn strict_ne(ctx: &mut Ctx, x: &Value, y: &Value) -> Result<bool, RuntimeError> {
    Ok(!strict_eq(ctx, x, y)?)
}

/// The `==` operator for a version: strict in v4+ (v1–3 would use [`loose_eq`]).
pub fn equals(ctx: &mut Ctx, x: &Value, y: &Value) -> Result<bool, RuntimeError> {
    if ctx.v(4) {
        strict_eq(ctx, x, y)
    } else {
        loose_eq(ctx, x, y)
    }
}

fn strict_eq_d(ctx: &mut Ctx, x: &Value, y: &Value, d: usize) -> Result<bool, RuntimeError> {
    if x.is_null() || y.is_null() {
        return Ok(x.is_null() && y.is_null());
    }
    match (x, y) {
        (Value::Int(a), Value::Int(b)) => Ok(a == b),
        (Value::Str(a), Value::Str(b)) => {
            let n = crate::render::string_equals_cost(a, b);
            if n > 0 {
                ctx.charge(n as i64)?;
            }
            Ok(a == b)
        }
        (Value::Bool(a), Value::Bool(b)) => Ok(a == b),
        (Value::Real(a), Value::Real(b)) => Ok(a == b),
        (Value::Object(_), Value::Object(_))
        | (Value::Instance(_), _)
        | (_, Value::Instance(_)) => Ok(x.same_ref(y)),
        _ => {
            if x.type_id() != y.type_id() {
                return Ok(false);
            }
            loose_eq_d(ctx, x, y, d)
        }
    }
}

/// Java `equals` as the reference bills it (`valueEquals`, operations §3.2): native equality,
/// plus the unchecked cost of comparing two distinct strings ([`string_equals_cost`]) or two
/// distinct big integers ([`bigops::compare_cost`]). Used by `search(a, v, from)`,
/// `arrayRemoveAll`, `mapRemoveAll`, `mapContains` (before v5) and legacy key lookups.
///
/// [`string_equals_cost`]: crate::render::string_equals_cost
pub fn value_equals(ctx: &mut Ctx, a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Str(x), Value::Str(y)) => {
            ctx.charge_unchecked(crate::render::string_equals_cost(x, y) as i64);
            x == y
        }
        (Value::Big(x), Value::Big(y)) => {
            if !Rc::ptr_eq(x, y) {
                ctx.charge_unchecked(bigops::compare_cost(&x.value, &y.value));
            }
            x.value == y.value
        }
        _ => a.native_eq(b),
    }
}

/// Loose equality `eq` (semantics §4.10): `switch`, element-wise container comparisons.
pub fn loose_eq(ctx: &mut Ctx, x: &Value, y: &Value) -> Result<bool, RuntimeError> {
    loose_eq_d(ctx, x, y, 0)
}

fn num_is_zero(v: &Value) -> bool {
    match v {
        Value::Int(i) => *i == 0,
        Value::Real(r) => *r == 0.0,
        Value::Big(b) => b.value.is_zero(),
        _ => false,
    }
}

fn num_as_f64(v: &Value) -> f64 {
    match v {
        Value::Int(i) => *i as f64,
        Value::Real(r) => *r,
        Value::Big(b) => crate::numfmt::bigint_to_f64(&b.value),
        _ => 0.0,
    }
}

fn num_eq_one(v: &Value) -> bool {
    match v {
        Value::Int(i) => *i == 1,
        Value::Real(r) => *r == 1.0,
        Value::Big(b) => b.value == BigInt::from(1),
        _ => false,
    }
}

/// `"false"`, `"0"`, `""` mean false; any other string means true.
fn string_truth(s: &LStr) -> bool {
    !(s.is_empty() || s.eq_str("0") || s.eq_str("false"))
}

/// Number (left) against a string (right), semantics §4.10 step 3.
fn number_vs_string(
    ctx: &mut Ctx,
    x: &Value,
    s: &LStr,
    mirror: bool,
) -> Result<bool, RuntimeError> {
    if s.is_empty() || s.eq_str("false") || s.eq_str("0") {
        return Ok(num_is_zero(x));
    }
    if s.eq_str("true") {
        return Ok(!num_is_zero(x));
    }
    if s.eq_str("1") {
        return Ok(num_eq_one(x));
    }
    ctx.charge(s.len() as i64)?;
    if mirror || matches!(x, Value::Real(_)) {
        return Ok(match parse_java_double(s.units()) {
            Some(p) => num_as_f64(x) == p,
            None => false,
        });
    }
    Ok(match parse_int(s.units()) {
        Some(p) => match x {
            Value::Int(i) => *i == p as i64,
            Value::Big(b) => b.value == BigInt::from(p),
            _ => false,
        },
        None => false,
    })
}

fn loose_eq_d(ctx: &mut Ctx, x: &Value, y: &Value, d: usize) -> Result<bool, RuntimeError> {
    if d > MAX_NATIVE_DEPTH {
        return Err(stack_overflow());
    }
    // 1.
    if let (Value::Int(a), Value::Int(b)) = (x, y) {
        return Ok(a == b);
    }
    if x.is_null() {
        return Ok(y.is_null());
    }
    // 2.
    if (is_big(x) && matches!(y, Value::Big(_) | Value::Int(_) | Value::Bool(_)))
        || (is_big(y) && matches!(x, Value::Int(_) | Value::Bool(_)))
    {
        if let (Value::Big(a), Value::Big(b)) = (x, y) {
            bigops::charge_compare(ctx, &a.value, &b.value)?;
        }
        return Ok(integer_like(x) == integer_like(y));
    }
    match x {
        Value::Legacy(a) => legacy_eq(ctx, a, y, d),
        // 3.
        Value::Int(_) | Value::Real(_) | Value::Big(_) => match y {
            Value::Int(_) | Value::Real(_) | Value::Big(_) => Ok(num_as_f64(x) == num_as_f64(y)),
            Value::Legacy(b) => legacy_eq(ctx, b, x, d),
            Value::Bool(b) => Ok(if *b { !num_is_zero(x) } else { num_is_zero(x) }),
            Value::Str(s) => number_vs_string(ctx, x, s, false),
            Value::Null => Ok(false),
            other => Ok(num_as_f64(x) == real(ctx, other)?),
        },
        // 4.
        Value::Bool(a) => match y {
            Value::Legacy(b) => legacy_eq(ctx, b, x, d),
            Value::Str(s) => Ok(*a == string_truth(s)),
            Value::Int(_) | Value::Real(_) | Value::Big(_) => Ok(*a == !num_is_zero(y)),
            Value::Function(_) => Ok(*a),
            Value::Bool(b) => Ok(a == b),
            _ => Ok(false),
        },
        // 5.
        Value::Array(a) => match y {
            Value::Array(b) => {
                ctx.charge(1)?;
                if a.len() != b.len() {
                    return Ok(false);
                }
                let n = a.len();
                if n > 0 {
                    ctx.charge(n as i64)?;
                }
                for i in 0..n {
                    let (ea, eb) = match (a.get(i), b.get(i)) {
                        (Some(ea), Some(eb)) => (ea, eb),
                        _ => return Ok(false),
                    };
                    if !loose_eq_d(ctx, &ea, &eb, d + 1)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            _ => Ok(false),
        },
        // 6.
        Value::Map(a) => match y {
            Value::Map(b) => {
                ctx.charge(1)?;
                if a.len() != b.len() {
                    return Ok(false);
                }
                let n = a.len();
                if n > 0 {
                    ctx.charge(2 * n as i64)?;
                }
                for (k, va) in a.entries() {
                    ctx.charge_unchecked(2);
                    // `get`, then `containsKey` only to tell a null value from an absent key.
                    match b.get(&k) {
                        Some(Value::Null) | None => {
                            if !va.is_null() || !b.contains_key(&k) {
                                return Ok(false);
                            }
                        }
                        Some(vb) => {
                            if !loose_eq_d(ctx, &va, &vb, d + 1)? {
                                return Ok(false);
                            }
                        }
                    }
                }
                Ok(true)
            }
            _ => Ok(false),
        },
        // 7.
        Value::Set(a) => match y {
            Value::Set(b) => {
                ctx.charge(1)?;
                // Oracle: the `C(2n)` charge only happens when both sizes are equal
                // (`<'a', 'b'> == <'a', 'b', 'c', 'd'>` costs 14).
                if a.len() != b.len() {
                    return Ok(false);
                }
                ctx.charge(2 * a.len() as i64)?;
                Ok(a.values().iter().all(|v| b.contains(v)))
            }
            _ => Ok(false),
        },
        // 8.
        Value::Function(_) if matches!(y, Value::Legacy(_)) => match y {
            Value::Legacy(b) => legacy_eq(ctx, b, x, d),
            _ => Ok(false),
        },
        Value::Function(f) => match y {
            Value::Bool(b) => Ok(*b),
            Value::Function(g) => Ok(f.same(g)),
            _ => Ok(false),
        },
        // 9.
        Value::Str(s) => match y {
            Value::Str(t) => {
                ctx.charge(s.len().min(t.len()) as i64)?;
                Ok(s == t)
            }
            // Legacy spec §3.3.3: string on the left.
            Value::Legacy(b) => {
                if s.is_empty() || s.eq_str("false") {
                    return Ok(b.is_empty());
                }
                if b.len() == 1 || s.eq_str("true") {
                    return match b.value_at(0) {
                        Some(v) => loose_eq_d(ctx, x, &v, d + 1),
                        None => Ok(false),
                    };
                }
                Ok(false)
            }
            Value::Int(_) | Value::Real(_) | Value::Big(_) => number_vs_string(ctx, y, s, true),
            Value::Bool(b) => Ok(string_truth(s) == *b),
            _ => Ok(false),
        },
        // 10.
        _ => Ok(x.native_eq(y)),
    }
}

/// Loose equality with a legacy array `a` on one side (legacy spec §3.3; `other` is the other
/// operand, `a` is taken as the left one).
fn legacy_eq(
    ctx: &mut Ctx,
    a: &crate::legacy::LegacyArray,
    other: &Value,
    d: usize,
) -> Result<bool, RuntimeError> {
    if let Value::Legacy(b) = other {
        ctx.charge(1)?;
        if a.len() != b.len() {
            return Ok(false);
        }
        let n = a.len();
        if n > 0 {
            ctx.charge(n as i64)?;
        }
        for i in 0..n {
            let (Some((ka, va)), Some((kb, vb))) = (a.entry_at(i), b.entry_at(i)) else {
                return Ok(false);
            };
            if !ka.native_eq(&kb) || !loose_eq_d(ctx, &va, &vb, d + 1)? {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if a.len() == 1 {
        let v = a.value_at(0).unwrap_or_default();
        // `[null] == null` is true in v1 only.
        if other.is_null() {
            return Ok(v.is_null() && ctx.version.0 == 1);
        }
        return loose_eq_d(ctx, &v, other, d + 1);
    }
    Ok(match other {
        Value::Bool(b) => !a.is_empty() == *b,
        Value::Str(s) => {
            if s.is_empty() || s.eq_str("false") {
                a.is_empty()
            } else if s.eq_str("true") {
                !a.is_empty()
            } else {
                false
            }
        }
        Value::Int(_) | Value::Real(_) | Value::Big(_) => {
            a.is_empty() && longint(ctx, other)? as i32 == 0
        }
        _ => false,
    })
}

// ---------------------------------------------------------------------------------------------
// in / instanceof

/// `v in c` (semantics §4.12; operations §3.2 charges).
pub fn contains(h: &mut dyn Host, v: &Value, c: &Value) -> Result<bool, RuntimeError> {
    match c {
        Value::Array(a) => {
            let ctx = h.ctx();
            ctx.charge_unchecked(1);
            let items = a.to_vec();
            for (i, e) in items.iter().enumerate() {
                if strict_eq(ctx, v, e)? {
                    ctx.charge(i as i64)?;
                    return Ok(true);
                }
            }
            ctx.charge(items.len() as i64)?;
            Ok(false)
        }
        Value::Map(m) => Ok(m.contains_key(v)),
        Value::Legacy(a) => crate::legacy::contains(h.ctx(), a, v),
        Value::Set(s) => Ok(s.contains(v)),
        Value::Interval(iv) => {
            h.ctx().charge(1)?;
            interval_contains(h.ctx(), iv, v)
        }
        Value::Object(o) => {
            h.ctx().charge(1)?;
            Ok(match v {
                Value::Str(name) => o
                    .field(name)
                    .is_some_and(|f| f.visibility == Visibility::Public),
                _ => false,
            })
        }
        Value::Instance(inst) => {
            h.ctx().charge(1)?;
            Ok(match v {
                Value::Str(name) => {
                    let name = name.to_string_lossy();
                    inst.class
                        .all_fields()
                        .iter()
                        .any(|f| *f.name == *name && f.visibility == Visibility::Public)
                }
                _ => false,
            })
        }
        _ => {
            h.ctx().charge(1)?;
            log_error(
                h,
                ErrorCode::OperatorInOnInvalidContainer,
                std::slice::from_ref(c),
            )?;
            Ok(false)
        }
    }
}

/// Interval membership: an integer is tested exactly on integer intervals, anything else
/// through `real(v)`.
pub fn interval_contains(
    ctx: &mut Ctx,
    iv: &crate::value::Interval,
    v: &Value,
) -> Result<bool, RuntimeError> {
    match v {
        Value::Int(i) if iv.is_int() => Ok(iv.contains_int(*i)),
        other => {
            let x = real(ctx, other)?;
            Ok(iv.contains_real(x))
        }
    }
}

/// `v instanceof c` (semantics §4.13): `C(2)`; a non-class right side logs
/// `INSTANCEOF_MUST_BE_CLASS`.
pub fn instance_of(h: &mut dyn Host, v: &Value, c: &Value) -> Result<bool, RuntimeError> {
    h.ctx().charge(2)?;
    match c {
        Value::Class(class) => {
            let vc = h.ctx().classes.class_of(v);
            Ok(vc.is_subclass_of(class))
        }
        _ => {
            log_error(h, ErrorCode::InstanceofMustBeClass, &[])?;
            Ok(false)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Cloning

/// `clone(v, depth)` (semantics §2.10.4; charges operations §3.3).
pub fn clone_value(ctx: &mut Ctx, v: &Value, depth: i32) -> Result<Value, RuntimeError> {
    clone_value_d(ctx, v, depth, 0)
}

/// [`clone_value`] with a recursion guard.
pub fn clone_value_d(
    ctx: &mut Ctx,
    v: &Value,
    depth: i32,
    guard: usize,
) -> Result<Value, RuntimeError> {
    if depth == 0 {
        return Ok(v.clone());
    }
    if guard > MAX_NATIVE_DEPTH {
        return Err(stack_overflow());
    }
    let next = depth.wrapping_sub(1);
    let ram = ctx.ram.clone();
    match v {
        // Legacy spec §4: v1 copies legacy arrays deeply whatever the depth (≥ 1).
        Value::Legacy(a) => {
            let deep = ctx.version.0 == 1;
            Ok(Value::Legacy(crate::legacy::clone_array(
                ctx, a, depth, deep, guard,
            )?))
        }
        Value::Array(a) => {
            let items = a.to_vec();
            ctx.charge(1 + items.len() as i64)?;
            let mut out = Vec::with_capacity(items.len());
            for e in items {
                out.push(clone_value_d(ctx, &e, next, guard + 1)?);
            }
            Ok(Value::Array(Array::from_vec(&ram, out)?))
        }
        Value::Map(m) => {
            let entries = m.entries();
            ctx.charge(1 + entries.len() as i64)?;
            let r = Map::new(&ram)?;
            for (k, val) in entries {
                let c = clone_value_d(ctx, &val, next, guard + 1)?;
                r.insert(k, c)?;
            }
            Ok(Value::Map(r))
        }
        Value::Set(s) => {
            let items = s.values();
            ctx.charge(1 + items.len() as i64)?;
            let r = Set::new(&ram)?;
            for e in items {
                let c = clone_value_d(ctx, &e, next, guard + 1)?;
                r.insert(c)?;
            }
            Ok(Value::Set(r))
        }
        Value::Object(o) => {
            let fields = o.fields();
            ctx.charge(1)?;
            ctx.charge(fields.len() as i64)?;
            let r = Object::new(&ram)?;
            for (name, f) in fields {
                ctx.charge(1)?;
                let c = clone_value_d(ctx, &f.value, next, guard + 1)?;
                r.set_field(
                    name,
                    ObjectField {
                        value: c,
                        visibility: f.visibility,
                        is_final: f.is_final,
                    },
                )?;
            }
            Ok(Value::Object(r))
        }
        Value::Instance(inst) => {
            let values = inst.values();
            ctx.charge(1 + values.len() as i64)?;
            let mut out = Vec::with_capacity(values.len());
            for e in values {
                out.push(clone_value_d(ctx, &e, next, guard + 1)?);
            }
            Ok(Value::Instance(Instance::new(
                &ram,
                inst.class.clone(),
                out,
            )?))
        }
        other => Ok(other.clone()),
    }
}

/// Saturating conversion of a 64-bit value to `usize` index space (helper).
pub fn to_index(i: i64) -> Option<usize> {
    i.to_usize()
}
