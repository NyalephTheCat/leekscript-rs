//! Big-integer arithmetic with the size cap and the operation charges of operations §3.11.
//!
// Charges (oracle bcc97d9, upstream 7d80a61 "cost of big_integer by their size in words"),
// with `words(x) = ⌈bits(x) / 64⌉`:
// * every big result is a *creation*: `C(16)`;
// * add/sub/and/or/xor/not: `C(1 + 3·max(words))` over the operands;
// * mul: `C(mulCost(bitsA, bitsB))`, mulCost(a, b) = 1 + ⌊max(1, a/64)·max(1, b/64)·4 / 8⌋;
// * div/mod: `C(max(mulCost(bitsA, bitsB), 1 + 3·words(dividend)))`;
// * pow: trivial cases `C(1 + ⌊bits/1000⌋)`, otherwise `C(mulCost(r/2, r/2))`, r = exp × bits;
// * shifts: `C(1 + words(max(0, bits + shift)))`, predicted from the operand (`0 << n` pays n bits);
// * setBit: `C(1 + 2·words(result))`.

use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{One, Signed, Zero};

use crate::ctx::Ctx;
use crate::error::RuntimeError;
use crate::render::java_bit_length;
use crate::value::Value;

/// Bits of a big integer compared per operation (comparisons, hash-key lookups): nothing
/// below this size.
pub const BIG_BITS_PER_OPERATION: i64 = 512;

/// Operations of comparing two big integers (`==`, `<`, …): `⌊min(bitsA, bitsB) / 512⌋`
/// (operations §3.11).
pub fn compare_cost(a: &BigInt, b: &BigInt) -> i64 {
    bits(a).min(bits(b)) / BIG_BITS_PER_OPERATION
}

/// Charges [`compare_cost`] (checked, and only when non-zero).
pub fn charge_compare(ctx: &mut Ctx, a: &BigInt, b: &BigInt) -> Result<(), RuntimeError> {
    let n = compare_cost(a, b);
    if n > 0 {
        ctx.charge(n)?;
    }
    Ok(())
}

/// Operations of looking a big integer up as a hash key: `⌊bits / 512⌋`.
pub fn key_cost(a: &BigInt) -> i64 {
    bits(a) / BIG_BITS_PER_OPERATION
}

/// Maximum size of a big integer, in bits.
pub const MAX_BIG_BITS: u64 = 1 << 20;

fn bits(b: &BigInt) -> i64 {
    java_bit_length(b) as i64
}

/// The `OUT_OF_MEMORY` refusing a big integer predicted to have `bits` bits, preceded by the
/// reference's warning line (`[BigInteger] résultat trop grand : N bits (max 1048576)`).
pub fn too_big(bits: i64) -> RuntimeError {
    RuntimeError::out_of_memory(Some(format!(
        "[BigInteger] résultat trop grand : {bits} bits (max {MAX_BIG_BITS})"
    )))
}

/// Operations of creating a big integer.
pub const CREATION_COST: i64 = 16;

/// Creates a big-integer value: size check (`OUT_OF_MEMORY` over 2^20 bits), creation charge
/// `C(16)`, RAM `⌊bits/64⌋`.
pub fn make(ctx: &mut Ctx, v: BigInt) -> Result<Value, RuntimeError> {
    let b = java_bit_length(&v);
    if b > MAX_BIG_BITS {
        return Err(too_big(b as i64));
    }
    ctx.charge(CREATION_COST)?;
    Value::big(&ctx.ram, v)
}

/// 64-bit words of a number of `bits` bits.
pub fn words(bits: i64) -> i64 {
    (bits + 63) / 64
}

fn mul_cost(a: i64, b: i64) -> i64 {
    1 + (a / 64).max(1) * (b / 64).max(1) * 4 / 8
}

/// Linear operations (`+ - & | ^ ~`): 3 per word of the largest operand.
fn linear_cost(a: i64, b: i64) -> i64 {
    1 + 3 * words(a.max(b))
}

/// Binary big-integer operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BigOp {
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `\` (truncating division)
    Div,
    /// `%` (remainder, sign of the dividend)
    Rem,
    /// `&`
    And,
    /// `|`
    Or,
    /// `^`
    Xor,
}

/// Applies a binary big-integer operator (division by zero is the fatal
/// `DIVISION_BY_ZERO`).
pub fn binop(ctx: &mut Ctx, op: BigOp, a: &BigInt, b: &BigInt) -> Result<Value, RuntimeError> {
    let (ba, bb) = (bits(a), bits(b));
    let r = match op {
        BigOp::Add | BigOp::Sub => {
            ctx.charge(linear_cost(ba, bb))?;
            if op == BigOp::Add { a + b } else { a - b }
        }
        BigOp::Mul => {
            if (ba + bb) as u64 > MAX_BIG_BITS {
                return Err(too_big(ba + bb));
            }
            ctx.charge(mul_cost(ba, bb))?;
            a * b
        }
        BigOp::Div | BigOp::Rem => {
            // At least one pass over the dividend.
            ctx.charge(mul_cost(ba, bb).max(1 + 3 * words(ba)))?;
            if b.is_zero() {
                return Err(RuntimeError::big_division_by_zero_in(ctx.v(5)));
            }
            if op == BigOp::Div { a / b } else { a % b }
        }
        BigOp::And | BigOp::Or | BigOp::Xor => {
            ctx.charge(linear_cost(ba, bb))?;
            match op {
                BigOp::And => a & b,
                BigOp::Or => a | b,
                _ => a ^ b,
            }
        }
    };
    make(ctx, r)
}

/// Exact power with a non-negative 32-bit exponent; refuses results predicted over 2^20 bits.
pub fn pow(ctx: &mut Ctx, base: &BigInt, exp: u32) -> Result<Value, RuntimeError> {
    let b = bits(base);
    if exp == 0 || b <= 1 {
        ctx.charge(1 + b / 1000)?;
        return make(ctx, num_traits::pow::Pow::pow(base, exp));
    }
    let r = exp as i64 * b;
    if r as u64 > MAX_BIG_BITS {
        return Err(too_big(r));
    }
    ctx.charge(mul_cost(r / 2, r / 2))?;
    make(ctx, num_traits::pow::Pow::pow(base, exp))
}

/// Shift left by `count` (negative = right shift), count already clamped to i32.
pub fn shift_left(ctx: &mut Ctx, a: &BigInt, count: i64) -> Result<Value, RuntimeError> {
    let b = bits(a);
    if count > 0 && (b + count) as u64 > MAX_BIG_BITS {
        return Err(too_big(b + count));
    }
    let mag = count.unsigned_abs() as i64;
    let r = if count >= 0 {
        a << (count as usize)
    } else {
        floor_shr(a, mag as u64)
    };
    // One operation per word of the result, as predicted from the operand: `0 << n` pays for
    // `n` bits though the result is 0.
    ctx.charge(1 + words((b + count).max(0)))?;
    make(ctx, r)
}

/// Arithmetic shift right (floor division by a power of two, Java semantics).
pub fn floor_shr(a: &BigInt, n: u64) -> BigInt {
    if n == 0 {
        return a.clone();
    }
    if a.is_negative() {
        let d = BigInt::one() << (n as usize);
        a.div_floor(&d)
    } else {
        a >> (n as usize)
    }
}

/// Bitwise not (`-a - 1`).
pub fn not(ctx: &mut Ctx, a: &BigInt) -> Result<Value, RuntimeError> {
    ctx.charge(linear_cost(bits(a), 0))?;
    make(ctx, -a - 1)
}

/// Negation.
pub fn neg(ctx: &mut Ctx, a: &BigInt) -> Result<Value, RuntimeError> {
    make(ctx, -a)
}
