//! Number / Math functions (stdlib §3).
//!
//! Transcendental functions follow `java.lang.Math` through [`crate::jmath`] (spec §3
//! "Precision").

use num_bigint::{BigInt, BigUint};
use num_traits::{Signed, Zero};

use crate::bigops::{self, MAX_BIG_BITS};
use crate::ctx::Host;
use crate::error::RuntimeError;
use crate::jmath;
use crate::numfmt::shortest_digits;
use crate::operators::java_pow;
use crate::render::java_bit_length;
use crate::value::Value;

use super::{arg, int_param, real_param};

fn r1(h: &mut dyn Host, args: &[Value], f: fn(f64) -> f64) -> Result<Value, RuntimeError> {
    Ok(Value::Real(match real_param(h, args, 0)? {
        Some(x) => f(x),
        None => 0.0,
    }))
}

fn r2(h: &mut dyn Host, args: &[Value], f: fn(f64, f64) -> f64) -> Result<Value, RuntimeError> {
    let a = real_param(h, args, 0)?;
    let b = real_param(h, args, 1)?;
    Ok(Value::Real(match (a, b) {
        (Some(a), Some(b)) => f(a, b),
        _ => 0.0,
    }))
}

/// `abs(x)`.
pub fn abs(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    match arg(args, 0) {
        Value::Int(i) => Ok(Value::Int(i.wrapping_abs())),
        Value::Big(b) => bigops::make(h.ctx(), b.value.abs()),
        _ => r1(h, args, f64::abs),
    }
}

fn java_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_negative() { a } else { b }
    } else if a <= b {
        a
    } else {
        b
    }
}

fn java_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_positive() { a } else { b }
    } else if a >= b {
        a
    } else {
        b
    }
}

fn min_max(h: &mut dyn Host, args: &[Value], is_min: bool) -> Result<Value, RuntimeError> {
    match (arg(args, 0), arg(args, 1)) {
        (Value::Int(a), Value::Int(b)) => Ok(Value::Int(if is_min { a.min(b) } else { a.max(b) })),
        // Oracle: with a big operand, both are converted (`C(4)` per non-big operand) and the
        // result is a new big integer (`C(4)`): `max(5L, 3L)` costs 4 more than its literals.
        (x, y) if matches!(x, Value::Big(_)) || matches!(y, Value::Big(_)) => {
            let a = crate::convert::to_big(h.ctx(), &x)?;
            let b = crate::convert::to_big(h.ctx(), &y)?;
            let pick_a = if is_min { a <= b } else { a >= b };
            bigops::make(h.ctx(), if pick_a { a } else { b })
        }
        _ => r2(h, args, if is_min { java_min } else { java_max }),
    }
}

/// `min(a, b)`.
pub fn min(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    min_max(h, args, true)
}

/// `max(a, b)`.
pub fn max(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    min_max(h, args, false)
}

/// `cos(x)`.
pub fn cos(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    r1(h, args, jmath::cos)
}
/// `sin(x)`.
pub fn sin(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    r1(h, args, jmath::sin)
}
/// `tan(x)`.
pub fn tan(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    r1(h, args, jmath::tan)
}
/// `acos(x)`.
pub fn acos(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    r1(h, args, jmath::acos)
}
/// `asin(x)`.
pub fn asin(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    r1(h, args, jmath::asin)
}
/// `atan(x)`.
pub fn atan(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    r1(h, args, jmath::atan)
}
/// `atan2(y, x)`.
pub fn atan2(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    r2(h, args, jmath::atan2)
}
/// `toRadians(deg)`: one multiplication by the double constant.
pub fn to_radians(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    r1(h, args, |x| x * 0.017453292519943295)
}
/// `toDegrees(rad)`.
pub fn to_degrees(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    r1(h, args, |x| x * 57.29577951308232)
}
/// `sqrt(x)` (correctly rounded).
pub fn sqrt(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    r1(h, args, jmath::sqrt)
}
/// `cbrt(x)`.
pub fn cbrt(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    r1(h, args, jmath::cbrt)
}
/// `exp(x)`.
pub fn exp(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    r1(h, args, jmath::exp)
}
/// `log(x)` (natural logarithm).
pub fn log(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    r1(h, args, jmath::log)
}
/// `log10(x)`.
pub fn log10(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    r1(h, args, jmath::log10)
}
/// `log2(x)` = `log(x) / log(2)`.
pub fn log2(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    r1(h, args, jmath::log2)
}
/// `hypot(x, y)` (Java `StrictMath.hypot`, the fdlibm algorithm).
pub fn hypot(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    r2(h, args, java_hypot)
}

fn hi(x: f64) -> i32 {
    (x.to_bits() >> 32) as i32
}

fn with_hi(hi: i32) -> f64 {
    f64::from_bits((hi as u32 as u64) << 32)
}

/// fdlibm `hypot` as ported by Java's `StrictMath.hypot`: no intermediate overflow, ±∞ if
/// either argument is infinite (even with a NaN).
pub fn java_hypot(x: f64, y: f64) -> f64 {
    let mut a = x.abs();
    let mut b = y.abs();
    if !a.is_finite() || !b.is_finite() {
        if a == f64::INFINITY || b == f64::INFINITY {
            return f64::INFINITY;
        }
        return a + b;
    }
    if b > a {
        std::mem::swap(&mut a, &mut b);
    }
    let mut ha = hi(a);
    let mut hb = hi(b);
    if ha.wrapping_sub(hb) > 0x3c0_0000 {
        return a + b;
    }
    let mut k: i32 = 0;
    let two_m600 = libm::scalbn(1.0, -600);
    let two_p600 = libm::scalbn(1.0, 600);
    if a > f64::from_bits(0x5f30_0000_ffff_ffff) {
        ha -= 0x2580_0000;
        hb -= 0x2580_0000;
        a *= two_m600;
        b *= two_m600;
        k += 600;
    }
    if b < libm::scalbn(1.0, -500) {
        if b < f64::MIN_POSITIVE {
            if b == 0.0 {
                return a;
            }
            let t1 = libm::scalbn(1.0, 1022);
            b *= t1;
            a *= t1;
            k -= 1022;
        } else {
            ha += 0x2580_0000;
            hb += 0x2580_0000;
            a *= two_p600;
            b *= two_p600;
            k -= 600;
        }
    }
    let mut w = a - b;
    if w > b {
        let t1 = with_hi(ha);
        let t2 = a - t1;
        w = libm::sqrt(t1 * t1 - (b * (-b) - t2 * (a + t1)));
    } else {
        a += a;
        let y1 = with_hi(hb);
        let y2 = b - y1;
        let t1 = with_hi(ha.wrapping_add(0x0010_0000));
        let t2 = a - t1;
        w = libm::sqrt(t1 * y1 - (w * (-w) - (t1 * y2 + t2 * b)));
    }
    if k != 0 { libm::scalbn(1.0, k) * w } else { w }
}

/// Java `Math.round(double)`: `floor(x + 1/2)` computed exactly, NaN → 0, saturating.
pub fn java_round(x: f64) -> i64 {
    if x.is_nan() {
        return 0;
    }
    if !x.is_finite() || x.abs() >= 4503599627370496.0 {
        return x as i64;
    }
    let (m, q) = crate::numfmt::decompose(x);
    if q >= 0 {
        return x as i64;
    }
    let nq = -q;
    if nq > 100 {
        return 0;
    }
    let sm: i128 = if x < 0.0 { -(m as i128) } else { m as i128 };
    let num = 2 * sm + (1i128 << nq);
    let den = 1i128 << (nq + 1);
    num.div_euclid(den) as i64
}

fn int_or_real(h: &mut dyn Host, args: &[Value], f: fn(f64) -> i64) -> Result<Value, RuntimeError> {
    match arg(args, 0) {
        Value::Int(i) => Ok(Value::Int(i)),
        _ => Ok(Value::Int(match real_param(h, args, 0)? {
            Some(x) => f(x),
            None => 0,
        })),
    }
}

/// `floor(x)`.
pub fn floor(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    int_or_real(h, args, |x| x.floor() as i64)
}
/// `ceil(x)`.
pub fn ceil(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    int_or_real(h, args, |x| x.ceil() as i64)
}
/// `round(x)` (ties toward +∞).
pub fn round(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    int_or_real(h, args, java_round)
}

/// `pow(base, exp)`: two big integers → exact power, otherwise `Math.pow` on reals.
pub fn pow(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let (x, y) = (arg(args, 0), arg(args, 1));
    // Oracle: the big-integer version takes two integers, one of them big; anything else
    // is the real version (`pow(2L, 2.5)`, `pow(2L, "3")` and `pow(2L, null)` are reals).
    let integral = |v: &Value| matches!(v, Value::Int(_) | Value::Big(_));
    if integral(&x) && integral(&y) && (matches!(x, Value::Big(_)) || matches!(y, Value::Big(_))) {
        // Oracle: the library function converts the other operand to a big integer first
        // (a creation, charged), unlike the operator (`pow(2L, 10)` costs 4 more than
        // `2L ** 10`).
        let big = |h: &mut dyn Host, v: Value| -> Result<Value, RuntimeError> {
            match v {
                Value::Big(_) => Ok(v),
                other => {
                    let b = crate::convert::to_big(h.ctx(), &other)?;
                    Value::big(&h.ctx().ram.clone(), b)
                }
            }
        };
        let (x, y) = (big(h, x)?, big(h, y)?);
        return crate::operators::pow_with(h.ctx(), &x, &y, false);
    }
    r2(h, args, java_pow)
}

/// `signum(x)`.
pub fn signum(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    match arg(args, 0) {
        Value::Int(i) => Ok(Value::Int(i.signum())),
        Value::Big(b) => Ok(Value::Int(if b.value.is_positive() {
            1
        } else if b.value.is_negative() {
            -1
        } else {
            0
        })),
        _ => Ok(Value::Int(match real_param(h, args, 0)? {
            Some(x) if x > 0.0 => 1,
            Some(x) if x < 0.0 => -1,
            _ => 0,
        })),
    }
}

/// `rand()`: one `nextDouble()`.
pub fn rand(h: &mut dyn Host, _args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Real(h.ctx().rng.get_double()))
}

/// `randInt(a, b)`: uniform in `[min, max)` on 32-bit bounds; empty range → 0.
pub fn rand_int(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let (Some(a), Some(b)) = (int_param(h, args, 0)?, int_param(h, args, 1)?) else {
        return Ok(Value::Int(0));
    };
    // Oracle (upstream c0918bf): up to v4 the bounds `[min, max - 1]` are converted to int
    // (32 bits) once ordered.
    if !h.ctx().v(5) {
        let (min, max) = (a.min(b) as i32, a.max(b).wrapping_sub(1) as i32);
        return Ok(Value::Int(i64::from(h.ctx().rng.get_int(min, max))));
    }
    // `[min, max)`, drawn in the int range when both bounds fit (bounds beyond it are not
    // truncated).
    let (min, max) = (a.min(b), a.max(b).wrapping_sub(1));
    let rng = &mut h.ctx().rng;
    if min >= i32::MIN as i64 && max <= i32::MAX as i64 {
        return Ok(Value::Int(rng.get_int(min as i32, max as i32) as i64));
    }
    Ok(Value::Int(rng.get_long(min, max)))
}

/// `randReal(a, b)` / `randFloat(a, b)`: `lo + nextDouble() × (hi − lo)`.
pub fn rand_real(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let (Some(a), Some(b)) = (real_param(h, args, 0)?, real_param(h, args, 1)?) else {
        return Ok(Value::Real(0.0));
    };
    let (lo, hi) = if a > b { (b, a) } else { (a, b) };
    let d = h.ctx().rng.get_double();
    Ok(Value::Real(lo + d * (hi - lo)))
}

fn int0(h: &mut dyn Host, args: &[Value]) -> Result<Option<i64>, RuntimeError> {
    int_param(h, args, 0)
}

/// `bitCount(x)`.
pub fn bit_count(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    if let Value::Big(b) = arg(args, 0) {
        let bits = java_bit_length(&b.value) as i64;
        h.ctx().charge(1 + bits / 256)?;
        let n = if b.value.is_negative() {
            let m: BigInt = -&b.value - 1;
            popcount(&m)
        } else {
            popcount(&b.value)
        };
        return Ok(Value::Int(n));
    }
    Ok(Value::Int(
        int0(h, args)?.map_or(0, |x| x.count_ones() as i64),
    ))
}

fn popcount(b: &BigInt) -> i64 {
    b.magnitude()
        .to_u64_digits()
        .iter()
        .map(|d| d.count_ones() as i64)
        .sum()
}

/// `trailingZeros(x)`: 64 for 0; big integers: lowest set bit, −1 for 0.
pub fn trailing_zeros(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    if let Value::Big(b) = arg(args, 0) {
        let bits = java_bit_length(&b.value) as i64;
        h.ctx().charge(1 + bits / 512)?;
        return Ok(Value::Int(
            b.value.trailing_zeros().map_or(-1, |t| t as i64),
        ));
    }
    Ok(Value::Int(
        int0(h, args)?.map_or(0, |x| x.trailing_zeros() as i64),
    ))
}

/// `bitLength(x)`: `64 − leadingZeros(x)`; big integers: two's-complement length.
pub fn bit_length(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    if let Value::Big(b) = arg(args, 0) {
        return Ok(Value::Int(java_bit_length(&b.value) as i64));
    }
    Ok(Value::Int(
        int0(h, args)?.map_or(0, |x| 64 - x.leading_zeros() as i64),
    ))
}

/// `leadingZeros(x)`.
pub fn leading_zeros(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(
        int0(h, args)?.map_or(0, |x| x.leading_zeros() as i64),
    ))
}

/// `setBit(x, bit[, value])`.
pub fn set_bit(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let value = match args.get(2) {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(v) => crate::convert::longint(h.ctx(), v)? != 0,
    };
    if let Value::Big(b) = arg(args, 0) {
        let Some(bit) = int_param(h, args, 1)? else {
            return Ok(Value::Big(b));
        };
        if bit < 0 || b.value.bit(bit as u64) == value {
            h.ctx().charge(1)?;
            return Ok(Value::Big(b));
        }
        let bits = java_bit_length(&b.value) as i64;
        if bit as u64 >= MAX_BIG_BITS {
            return Err(bigops::too_big(bits.max(MAX_BIG_BITS as i64 + 1)));
        }
        let _ = bits;
        let mut n = b.value.clone();
        n.set_bit(bit as u64, value);
        // Oracle (bcc97d9): 2 per word of the result.
        h.ctx()
            .charge(1 + 2 * bigops::words(java_bit_length(&n) as i64))?;
        return bigops::make(h.ctx(), n);
    }
    let (Some(x), Some(bit)) = (int0(h, args)?, int_param(h, args, 1)?) else {
        return Ok(Value::Int(0));
    };
    let mask = 1i64.wrapping_shl((bit & 63) as u32);
    Ok(Value::Int(if value { x | mask } else { x & !mask }))
}

/// `testBit(x, bit)`.
pub fn test_bit(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    if let Value::Big(b) = arg(args, 0) {
        let Some(bit) = int_param(h, args, 1)? else {
            return Ok(Value::Bool(false));
        };
        return Ok(Value::Bool(bit >= 0 && b.value.bit(bit as u64)));
    }
    let (Some(x), Some(bit)) = (int0(h, args)?, int_param(h, args, 1)?) else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool((x >> (bit & 63)) & 1 != 0))
}

/// `bitReverse(x)`.
pub fn bit_reverse(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(int0(h, args)?.map_or(0, i64::reverse_bits)))
}

/// `byteReverse(x)`.
pub fn byte_reverse(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(int0(h, args)?.map_or(0, i64::swap_bytes)))
}

fn rotate(h: &mut dyn Host, args: &[Value], left: bool) -> Result<Value, RuntimeError> {
    let (Some(x), Some(n)) = (int0(h, args)?, int_param(h, args, 1)?) else {
        return Ok(Value::Int(0));
    };
    let n = ((n as i32) & 63) as u32;
    Ok(Value::Int(if left {
        x.rotate_left(n)
    } else {
        x.rotate_right(n)
    }))
}

/// `rotateLeft(x, n)`.
pub fn rotate_left(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    rotate(h, args, true)
}

/// `rotateRight(x, n)`.
pub fn rotate_right(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    rotate(h, args, false)
}

fn radix_string(h: &mut dyn Host, args: &[Value], radix: u32) -> Result<Value, RuntimeError> {
    if let Value::Big(b) = arg(args, 0) {
        let bits = java_bit_length(&b.value) as i64;
        h.ctx()
            .charge(2 + (bits * bits / 400) / radix as i64 + bits / 1000)?;
        return Ok(Value::from(b.value.to_str_radix(radix).as_str()));
    }
    let x = int0(h, args)?.unwrap_or(0) as u64;
    Ok(Value::from(
        if radix == 2 {
            format!("{x:b}")
        } else {
            format!("{x:x}")
        }
        .as_str(),
    ))
}

/// `binString(x)`.
pub fn bin_string(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    radix_string(h, args, 2)
}

/// `hexString(x)`.
pub fn hex_string(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    radix_string(h, args, 16)
}

/// `realBits(x)`: raw IEEE bits.
pub fn real_bits(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(
        real_param(h, args, 0)?.map_or(0, |x| x.to_bits() as i64),
    ))
}

/// `bitsToReal(i)`.
pub fn bits_to_real(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Real(
        int0(h, args)?.map_or(0.0, |x| f64::from_bits(x as u64)),
    ))
}

/// `isFinite(x)`.
pub fn is_finite(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Bool(
        real_param(h, args, 0)?.is_some_and(f64::is_finite),
    ))
}

/// `isInfinite(x)`.
pub fn is_infinite(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Bool(
        real_param(h, args, 0)?.is_some_and(f64::is_infinite),
    ))
}

/// `isNaN(x)`.
pub fn is_nan(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Bool(
        real_param(h, args, 0)?.is_some_and(f64::is_nan),
    ))
}

fn digit_counts(x: i64) -> [u32; 10] {
    let mut c = [0u32; 10];
    let mut v = x.unsigned_abs();
    while v > 0 {
        c[(v % 10) as usize] += 1;
        v /= 10;
    }
    c
}

/// `isPermutation(x, y)`: same multiset of decimal digits of `|x|` and `|y|`.
pub fn is_permutation(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let (Some(x), Some(y)) = (int0(h, args)?, int_param(h, args, 1)?) else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool(digit_counts(x) == digit_counts(y)))
}

/// `toFixed(x, digits)` (stdlib §3.12).
pub fn to_fixed(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(digits) = int_param(h, args, 1)? else {
        return Ok(Value::from(""));
    };
    let digits = digits.clamp(0, 100) as usize;
    let zeros = |n: usize| "0".repeat(n);
    match arg(args, 0) {
        Value::Int(i) => {
            let s = if digits == 0 {
                i.to_string()
            } else {
                format!("{i}.{}", zeros(digits))
            };
            // Oracle: integers pay the decimal formatting too (`toFixed(1, 2)` costs 41).
            h.ctx().charge(s.len() as i64 / 3)?;
            Ok(Value::from(s.as_str()))
        }
        Value::Big(b) => {
            let s = if digits == 0 {
                b.value.to_string()
            } else {
                format!("{}.{}", b.value, zeros(digits))
            };
            h.ctx().charge(s.len() as i64 / 3)?;
            Ok(Value::from(s.as_str()))
        }
        _ => {
            let Some(x) = real_param(h, args, 0)? else {
                return Ok(Value::from(""));
            };
            let s = real_to_fixed(x, digits);
            if x.is_finite() {
                h.ctx().charge(s.len() as i64 / 3)?;
            }
            Ok(Value::from(s.as_str()))
        }
    }
}

/// Decimal rounding of a double's shortest representation, half-up, plain notation.
pub fn real_to_fixed(x: f64, digits: usize) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "∞" } else { "-∞" }.into();
    }
    let n: BigUint = if x == 0.0 {
        BigUint::zero()
    } else {
        let (ds, e) = shortest_digits(x.abs());
        let d: BigUint = ds
            .iter()
            .map(|&c| (b'0' + c) as char)
            .collect::<String>()
            .parse()
            .unwrap_or_default();
        let shift = e as i64 - ds.len() as i64 + 1 + digits as i64;
        if shift >= 0 {
            d * BigUint::from(10u32).pow(shift as u32)
        } else {
            let p = BigUint::from(10u32).pow((-shift) as u32);
            let q = &d / &p;
            let r = &d % &p;
            if r * 2u32 >= p { q + 1u32 } else { q }
        }
    };
    let mut s = n.to_string();
    if s.len() <= digits {
        s = format!("{}{}", "0".repeat(digits + 1 - s.len()), s);
    }
    let body = if digits == 0 {
        s
    } else {
        let (i, f) = s.split_at(s.len() - digits);
        format!("{i}.{f}")
    };
    if x < 0.0 && !n.is_zero() {
        format!("-{body}")
    } else {
        body
    }
}
