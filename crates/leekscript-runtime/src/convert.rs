//! Implicit conversions (semantics §3): truthiness, `longint`, `real`, `integer` (i32),
//! internal `number`, conversion to big integers and the comparator sign rule.
//!
//! String → number conversions charge `C(len)` unless the string is `"true"`, `"false"` or
//! empty (operations §3.2).

use num_bigint::BigInt;
use num_traits::{ToPrimitive, Zero};

use crate::ctx::Ctx;
use crate::error::{ErrorCode, RuntimeError};
use crate::lstr::LStr;
use crate::numfmt::{bigint_to_f64, parse_int, parse_java_double, parse_long, shortest_digits};
use crate::value::{Bounds, Value};

/// Truthiness `bool(v)` (semantics §3.1). Scalars inline, the others out of line.
#[inline]
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Int(i) => *i != 0,
        Value::Real(r) => *r != 0.0,
        _ => truthy_ref(v),
    }
}

/// [`truthy`] of any value.
#[inline(never)]
fn truthy_ref(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Int(i) => *i != 0,
        Value::Real(r) => *r != 0.0,
        Value::Big(b) => !b.value.is_zero(),
        Value::Str(s) => !(s.is_empty() || s.eq_str("0") || s.eq_str("false")),
        Value::Array(a) => !a.is_empty(),
        Value::Legacy(a) => !a.is_empty(),
        Value::Map(m) => !m.is_empty(),
        Value::Set(s) => !s.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Instance(i) => i.class.field_count() != 0,
        Value::Interval(i) => !i.is_empty(),
        Value::Function(_) | Value::Class(_) => true,
    }
}

/// Java `(long) x`: toward zero, NaN → 0, saturating.
pub fn trunc(x: f64) -> i64 {
    x as i64
}

/// Java `(int) x` for a double: toward zero, NaN → 0, saturating at the i32 bounds.
pub fn trunc32(x: f64) -> i32 {
    x as i32
}

enum StrNum {
    Trivial(i64),
    Charged,
}

fn trivial_string(s: &LStr) -> StrNum {
    if s.eq_str("true") {
        StrNum::Trivial(1)
    } else if s.eq_str("false") || s.is_empty() {
        StrNum::Trivial(0)
    } else {
        StrNum::Charged
    }
}

/// `longint(v)`: conversion to a 64-bit integer (semantics §3.2).
pub fn longint(ctx: &mut Ctx, v: &Value) -> Result<i64, RuntimeError> {
    Ok(match v {
        Value::Null => 0,
        Value::Bool(b) => *b as i64,
        Value::Int(i) => *i,
        Value::Real(r) => trunc(*r),
        Value::Big(b) => big_low64(&b.value),
        Value::Str(s) => match trivial_string(s) {
            StrNum::Trivial(n) => n,
            StrNum::Charged => {
                ctx.charge(s.len() as i64)?;
                parse_long(s.units()).unwrap_or(s.len() as i64)
            }
        },
        Value::Array(a) => a.len() as i64,
        Value::Legacy(a) => a.len() as i64,
        Value::Map(m) => m.len() as i64,
        Value::Set(s) => s.len() as i64,
        Value::Object(o) => o.len() as i64,
        Value::Instance(i) => i.len() as i64,
        Value::Interval(i) => match i.size() {
            Value::Int(n) => n,
            Value::Real(r) => trunc(r),
            _ => 0,
        },
        // Spec §3.2.5: "function → 0 (class values are functions too, so also 0)".
        Value::Function(_) | Value::Class(_) => 0,
    })
}

/// `real(v)`: conversion to a double (semantics §3.3).
pub fn real(ctx: &mut Ctx, v: &Value) -> Result<f64, RuntimeError> {
    Ok(match v {
        Value::Null => 0.0,
        Value::Bool(b) => *b as i64 as f64,
        Value::Int(i) => *i as f64,
        Value::Real(r) => *r,
        Value::Big(b) => bigint_to_f64(&b.value),
        Value::Str(s) => match trivial_string(s) {
            StrNum::Trivial(n) => n as f64,
            StrNum::Charged => {
                ctx.charge(s.len() as i64)?;
                parse_java_double(s.units()).unwrap_or(s.len() as f64)
            }
        },
        Value::Interval(i) => match i.size() {
            Value::Int(n) => n as f64,
            Value::Real(r) => r,
            _ => 0.0,
        },
        other => longint(ctx, other)? as f64,
    })
}

/// `integer(v)`: conversion to a 32-bit int (semantics §3.4) — array write indices, slice
/// bounds, comparator results. Integers keep their **low 32 bits**; big integers are a fatal
/// host error.
pub fn int32(ctx: &mut Ctx, v: &Value) -> Result<i32, RuntimeError> {
    Ok(match v {
        Value::Null => 0,
        Value::Bool(b) => *b as i32,
        Value::Int(i) => *i as i32,
        Value::Real(r) => trunc32(*r),
        // Spec §3.4 (Open): big → Java RuntimeException("Valeur invalide"), fatal UNKNOWN_ERROR.
        Value::Big(_) => {
            return Err(RuntimeError::with_params(
                ErrorCode::UnknownError,
                vec!["Valeur invalide".into()],
            ));
        }
        Value::Str(s) => match trivial_string(s) {
            StrNum::Trivial(n) => n as i32,
            StrNum::Charged => {
                ctx.charge(s.len() as i64)?;
                parse_int(s.units()).unwrap_or(s.len() as i32)
            }
        },
        other => longint(ctx, other)? as i32,
    })
}

/// Internal `number(v)` (semantics §3.5): numbers unchanged, booleans 0/1, containers their
/// size, strings a real if `isReal` else their length, functions and null 0.
pub fn number(ctx: &mut Ctx, v: &Value) -> Result<Value, RuntimeError> {
    Ok(match v {
        Value::Int(_) | Value::Real(_) | Value::Big(_) => v.clone(),
        Value::Str(s) => match trivial_string(s) {
            StrNum::Trivial(n) => Value::Int(n),
            StrNum::Charged => {
                ctx.charge(s.len() as i64)?;
                match parse_java_double(s.units()) {
                    Some(r) => Value::Real(r),
                    None => Value::Int(s.len() as i64),
                }
            }
        },
        other => Value::Int(longint(ctx, other)?),
    })
}

/// Comparator result sign (semantics §3.5): a real gives its sign (NaN → 0), anything else
/// goes through [`int32`].
pub fn comparator_sign(ctx: &mut Ctx, v: &Value) -> Result<i32, RuntimeError> {
    match v {
        Value::Real(r) => Ok(if *r > 0.0 {
            1
        } else if *r < 0.0 {
            -1
        } else {
            0
        }),
        other => int32(ctx, other),
    }
}

/// Low 64 bits of a big integer (Java `BigInteger.longValue`).
pub fn big_low64(b: &BigInt) -> i64 {
    let (sign, digits) = b.to_u64_digits();
    let low = digits.first().copied().unwrap_or(0);
    if sign == num_bigint::Sign::Minus {
        (low as i64).wrapping_neg()
    } else {
        low as i64
    }
}

/// Exact integer part of a double's `Double.toString` decimal value (`BigDecimal.valueOf(x)`
/// then truncation); ±∞ and NaN go through `trunc`.
pub fn real_to_big(x: f64) -> BigInt {
    if !x.is_finite() {
        return BigInt::from(trunc(x));
    }
    if x == 0.0 {
        return BigInt::zero();
    }
    let (digits, e) = shortest_digits(x.abs());
    // value = 0.d1d2… × 10^(e+1); integer part keeps the first e+1 digits.
    if e < 0 {
        return BigInt::zero();
    }
    let int_len = e as usize + 1;
    let mut s = String::with_capacity(int_len);
    for i in 0..int_len {
        s.push((b'0' + digits.get(i).copied().unwrap_or(0)) as char);
    }
    let v: BigInt = s.parse().unwrap_or_default();
    if x < 0.0 { -v } else { v }
}

/// Conversion to a big integer (semantics §2.4.3).
pub fn to_big(ctx: &mut Ctx, v: &Value) -> Result<BigInt, RuntimeError> {
    let b = to_big_uncharged(v)?;
    if !matches!(v, Value::Big(_)) {
        // Oracle: converting a non-big operand creates a big integer, charged like any
        // creation (`5L + 5` costs 4 more than `5L + 5L` minus a literal).
        ctx.charge(4 + crate::render::java_bit_length(&b) as i64 / 1000)?;
    }
    Ok(b)
}

/// [`to_big`] without the creation charge.
pub fn to_big_uncharged(v: &Value) -> Result<BigInt, RuntimeError> {
    Ok(match v {
        Value::Big(b) => b.value.clone(),
        Value::Int(i) => BigInt::from(*i),
        Value::Real(r) => real_to_big(*r),
        Value::Bool(b) => BigInt::from(*b as i64),
        Value::Null => BigInt::zero(),
        Value::Str(s) => {
            // Spec §2.4.3 (Open): parsed in base 10; an invalid string is a Java
            // NumberFormatException, i.e. a fatal non-LeekScript error (UNKNOWN_ERROR here).
            // Oracle: the digits are checked before parsing — `(length − 2) × 3` bits (a
            // possible sign; ⌊log2 10⌋ bits per digit) over the limit is refused.
            let predicted = (s.len() as i64 - 2) * 3;
            if predicted > crate::bigops::MAX_BIG_BITS as i64 {
                return Err(crate::bigops::too_big(predicted));
            }
            let text = s.to_string_lossy();
            match parse_big_decimal_string(&text) {
                Some(b) => b,
                None => {
                    return Err(RuntimeError::with_params(
                        ErrorCode::UnknownError,
                        vec![format!("For input string: \"{text}\"")],
                    ));
                }
            }
        }
        // Spec §2.4.3: "anything else → 0 plus a plain log line" — the line goes to the host
        // output, not to the AI log; nothing is logged here.
        _ => BigInt::zero(),
    })
}

/// Java `new BigInteger(s)` (base 10): optional sign, ≥ 1 decimal digit (any Unicode digit).
fn parse_big_decimal_string(s: &str) -> Option<BigInt> {
    let units: Vec<u16> = s.encode_utf16().collect();
    let (neg, digits) = match units.first() {
        Some(&0x2d) => (true, &units[1..]),
        Some(&0x2b) => (false, &units[1..]),
        _ => (false, &units[..]),
    };
    if digits.is_empty() {
        return None;
    }
    let mut ascii = String::with_capacity(digits.len());
    for &u in digits {
        ascii.push(char::from_digit(crate::numfmt::java_digit(u)?, 10)?);
    }
    let v: BigInt = ascii.parse().ok()?;
    Some(if neg { -v } else { v })
}

/// Saturating conversion of a big integer to i64 (helper).
pub fn big_to_i64_saturating(b: &BigInt) -> i64 {
    b.to_i64()
        .unwrap_or(if b.sign() == num_bigint::Sign::Minus {
            i64::MIN
        } else {
            i64::MAX
        })
}

/// Interval bound as a double (integer infinite markers become ±∞).
pub fn bound_to_real(b: &Bounds) -> (f64, f64) {
    match *b {
        Bounds::Int(f, t) => (
            if f == i64::MIN {
                f64::NEG_INFINITY
            } else {
                f as f64
            },
            if t == i64::MAX {
                f64::INFINITY
            } else {
                t as f64
            },
        ),
        Bounds::Real(f, t) => (f, t),
    }
}
