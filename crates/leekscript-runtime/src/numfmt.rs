//! Java-exact number formatting and parsing.
//!
//! * `Double.toString` (JDK ≥ 19 algorithm, semantics §5.2),
//! * the version 1 real rendering (`DecimalFormat` fr_FR `#,##0.###`, `legacy.md` §5.1),
//! * the number syntax predicates `isInt` / `isLong` / `isReal` and the corresponding parsers
//!   (`Integer.parseInt`, `Long.parseLong`, `Double.parseDouble`, semantics §3.6),
//! * correctly rounded conversion of arbitrary-precision integers to `f64`.

use num_bigint::{BigInt, BigUint, Sign};
use num_traits::{One, ToPrimitive, Zero};
use std::cmp::Ordering;

/// Splits a finite double into `(mantissa, exponent)` with `|x| = mantissa × 2^exponent`.
pub fn decompose(x: f64) -> (u64, i32) {
    let bits = x.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    if exp == 0 {
        (frac, -1074)
    } else {
        (frac | (1u64 << 52), exp - 1075)
    }
}

fn pow10(k: u32) -> BigUint {
    BigUint::from(10u32).pow(k)
}

/// `(num, den)` with `|x| / 10^k = num / den` exactly.
fn scaled(x: f64, k: i32) -> (BigUint, BigUint) {
    let (m, q) = decompose(x);
    let mut num = BigUint::from(m);
    let mut den = BigUint::one();
    if q >= 0 {
        num <<= q as usize;
    } else {
        den <<= (-q) as usize;
    }
    if k >= 0 {
        den *= pow10(k as u32);
    } else {
        num *= pow10((-k) as u32);
    }
    (num, den)
}

fn round_trips(d: &BigUint, k: i32, x: f64) -> bool {
    format!("{d}e{k}").parse::<f64>().ok() == Some(x)
}

/// Shortest decimal digits of a finite, non-zero, positive double, Java style.
///
/// Returns `(digits, e)` with `x ≈ d1.d2…dn × 10^e`, no trailing zero digit. Among the
/// decimals that round to `x`, the ones with the fewest digits are kept; when that is a single
/// digit, two-digit decimals are admitted too; the closest to `x` wins, ties to an even digit.
pub fn shortest_digits(x: f64) -> (Vec<u8>, i32) {
    let s = format!("{:e}", x);
    let (mant, exp) = s.split_once('e').unwrap_or((&s, "0"));
    let e: i32 = exp.parse().unwrap_or(0);
    let digits: Vec<u8> = mant
        .bytes()
        .filter(u8::is_ascii_digit)
        .map(|b| b - b'0')
        .collect();
    if digits.len() == 1 {
        return two_digit_candidates(x, e).unwrap_or((digits, e));
    }
    if digits.last().is_some_and(|d| d % 2 == 1) {
        return break_tie_to_even(x, digits, e);
    }
    (digits, e)
}

fn digits_to_biguint(ds: &[u8]) -> BigUint {
    ds.iter()
        .map(|&c| (b'0' + c) as char)
        .collect::<String>()
        .parse()
        .unwrap_or_default()
}

/// Normalises `d × 10^k` to `(digits without trailing zeros, scientific exponent)`.
fn normalise(d: &BigUint, k: i32) -> (Vec<u8>, i32) {
    let text = d.to_string();
    let mut ds: Vec<u8> = text.bytes().map(|b| b - b'0').collect();
    let sci = k + ds.len() as i32 - 1;
    while ds.len() > 1 && ds.last() == Some(&0) {
        ds.pop();
    }
    (ds, sci)
}

/// Java picks the even candidate when `x` lies exactly halfway between two shortest
/// decimals; Rust's shortest formatting may pick the odd one.
fn break_tie_to_even(x: f64, digits: Vec<u8>, e: i32) -> (Vec<u8>, i32) {
    let n = digits.len();
    // Cheap filter: a tie means the exact value has n + 1 significant digits ending in 5.
    let wider = format!("{:.*e}", n, x);
    let wider_mant = wider.split_once('e').map_or(wider.as_str(), |p| p.0);
    if !wider_mant.ends_with('5') {
        return (digits, e);
    }
    let s = e - n as i32 + 1;
    let d = digits_to_biguint(&digits);
    let (num, den) = scaled(x, s);
    let other = if num > &d * &den {
        &d + 1u32
    } else {
        &d - 1u32
    };
    let tie = (&num << 1usize) == (&d + &other) * &den;
    if tie && (&other % 2u32).is_zero() && round_trips(&other, s, x) {
        return normalise(&other, s);
    }
    (digits, e)
}

/// The m = 1 rule: among the two-digit decimals adjacent to `x`, the closest that rounds to
/// `x` (ties to an even digit).
fn two_digit_candidates(x: f64, e: i32) -> Option<(Vec<u8>, i32)> {
    // Exact decimal exponent of x: the shortest form may have rounded up to 10^e.
    let (num, den) = scaled(x, e);
    let mag = if num < den { e - 1 } else { e };
    let k = mag - 1;
    let (num, den) = scaled(x, k);
    let f = &num / &den;
    let f1 = &f + 1u32;
    let ok_f = !f.is_zero() && round_trips(&f, k, x);
    let ok_f1 = round_trips(&f1, k, x);
    let chosen = match (ok_f, ok_f1) {
        (true, true) => {
            let two_num = &num << 1usize;
            let mid = (&f * 2u32 + 1u32) * &den;
            match two_num.cmp(&mid) {
                Ordering::Less => f,
                Ordering::Greater => f1,
                Ordering::Equal => {
                    if (&f % 2u32).is_zero() {
                        f
                    } else {
                        f1
                    }
                }
            }
        }
        (true, false) => f,
        (false, true) => f1,
        (false, false) => return None,
    };
    Some(normalise(&chosen, k))
}

/// Java `Double.toString(x)` (JDK ≥ 19): `NaN`, `Infinity`, `-Infinity`, `0.0`, `-0.0`,
/// plain notation for `10^-3 ≤ |x| < 10^7`, otherwise `d.dddE±n`.
pub fn java_double_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0.0" } else { "0.0" }.to_string();
    }
    let (digits, e) = shortest_digits(x.abs());
    let mut out = String::new();
    if x < 0.0 {
        out.push('-');
    }
    let ch = |d: &u8| (b'0' + d) as char;
    if (-3..7).contains(&e) {
        if e >= 0 {
            let int_len = e as usize + 1;
            for i in 0..int_len {
                out.push(digits.get(i).map(ch).unwrap_or('0'));
            }
            out.push('.');
            if digits.len() > int_len {
                out.extend(digits[int_len..].iter().map(ch));
            } else {
                out.push('0');
            }
        } else {
            out.push_str("0.");
            for _ in 0..(-e - 1) {
                out.push('0');
            }
            out.extend(digits.iter().map(ch));
        }
    } else {
        out.push(ch(&digits[0]));
        out.push('.');
        if digits.len() > 1 {
            out.extend(digits[1..].iter().map(ch));
        } else {
            out.push('0');
        }
        out.push('E');
        out.push_str(&e.to_string());
    }
    out
}

/// LeekScript real rendering (v2+): `∞`, `-∞`, `NaN`, otherwise `Double.toString`.
pub fn real_to_string(x: f64) -> String {
    if x.is_infinite() {
        return if x > 0.0 { "∞" } else { "-∞" }.to_string();
    }
    java_double_to_string(x)
}

/// Maximum number of fraction digits printed by [`real_to_string_v1`].
const V1_MAX_FRACTION_DIGITS: i32 = 3;

/// Grouping separator of the fr_FR locale (U+202F NARROW NO-BREAK SPACE).
const V1_GROUPING_SEPARATOR: char = '\u{202F}';

/// The shortest decimal digits of a positive double with their position and how they relate to
/// the exact binary value, as a `java.text.DigitList` holds them.
struct DigitList {
    /// Significant digits, without leading or trailing zeros.
    digits: Vec<u8>,
    /// Position of the decimal point: the value is `0.d1d2… × 10^decimal_at`.
    decimal_at: i32,
    /// The digits are above the exact value (the shortest conversion rounded up).
    rounded_up: bool,
    /// The digits are exactly the binary value.
    exact: bool,
}

impl DigitList {
    fn new(x: f64) -> Self {
        let (digits, e) = shortest_digits(x);
        let scale = e - digits.len() as i32 + 1;
        let (num, den) = scaled(x, scale);
        let decimal = digits_to_biguint(&digits) * den;
        DigitList {
            decimal_at: e + 1,
            rounded_up: decimal > num,
            exact: decimal == num,
            digits,
        }
    }

    /// `DigitList.shouldRoundUp` for HALF_EVEN, at digit index `pos`.
    fn should_round_up(&self, pos: usize) -> bool {
        let Some(&digit) = self.digits.get(pos) else {
            return false;
        };
        match digit.cmp(&5) {
            Ordering::Greater => true,
            Ordering::Less => false,
            Ordering::Equal if pos + 1 < self.digits.len() => {
                self.digits[pos + 1..].iter().any(|&d| d != 0)
            }
            Ordering::Equal if self.rounded_up => false,
            Ordering::Equal if !self.exact => true,
            Ordering::Equal => pos > 0 && self.digits[pos - 1] % 2 == 1,
        }
    }

    /// Rounds to `max_fraction` digits after the decimal point (fixed-point `DigitList.set`).
    fn round_fixed(&mut self, max_fraction: i32) {
        if -self.decimal_at > max_fraction {
            self.digits.clear();
            return;
        }
        if -self.decimal_at == max_fraction {
            if self.should_round_up(0) {
                self.digits = vec![1];
                self.decimal_at += 1;
            } else {
                self.digits.clear();
            }
            return;
        }
        let pos = (max_fraction + self.decimal_at) as usize;
        if pos >= self.digits.len() {
            return;
        }
        let up = self.should_round_up(pos);
        self.digits.truncate(pos);
        if up {
            // Propagate the carry; an all-nines prefix becomes a single `1` one place higher.
            while let Some(&9) = self.digits.last() {
                self.digits.pop();
            }
            match self.digits.last_mut() {
                Some(d) => *d += 1,
                None => {
                    self.digits.push(1);
                    self.decimal_at += 1;
                }
            }
        }
        while self.digits.last() == Some(&0) {
            self.digits.pop();
        }
    }
}

/// LeekScript real rendering in version 1: Java `DecimalFormat` with the fr_FR default pattern
/// `#,##0.###` (semantics `legacy.md` §5.1).
///
/// At most 3 fraction digits (HALF_EVEN rounding of the shortest decimal digits, ties decided by
/// the exact binary value), trailing zeros removed, `,` as decimal separator, the integer part
/// grouped by 3 digits with U+202F, no exponent notation (digits beyond the shortest
/// representation are zeros), `-0` for negative values that round to zero, `NaN`, `∞`, `-∞`.
pub fn real_to_string_v1(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    let mut out = String::new();
    if x.is_sign_negative() {
        out.push('-');
    }
    if x.is_infinite() {
        out.push('∞');
        return out;
    }
    let mut list = if x == 0.0 {
        DigitList {
            digits: Vec::new(),
            decimal_at: 0,
            rounded_up: false,
            exact: true,
        }
    } else {
        DigitList::new(x.abs())
    };
    list.round_fixed(V1_MAX_FRACTION_DIGITS);
    let ch = |d: u8| (b'0' + d) as char;
    let int_len = list.decimal_at.max(0) as usize;
    if int_len == 0 || list.digits.is_empty() {
        out.push('0');
    } else {
        for i in 0..int_len {
            if i > 0 && (int_len - i).is_multiple_of(3) {
                out.push(V1_GROUPING_SEPARATOR);
            }
            out.push(ch(list.digits.get(i).copied().unwrap_or(0)));
        }
    }
    if list.digits.len() > int_len {
        out.push(',');
        for _ in list.decimal_at..0 {
            out.push('0');
        }
        out.extend(list.digits[int_len..].iter().map(|&d| ch(d)));
    }
    out
}

/// Zero code points of the BMP decimal-digit blocks accepted by Java `Character.digit(c, 10)`.
const DIGIT_ZEROS: [u16; 37] = [
    0x0030, 0x0660, 0x06F0, 0x07C0, 0x0966, 0x09E6, 0x0A66, 0x0AE6, 0x0B66, 0x0BE6, 0x0C66, 0x0CE6,
    0x0D66, 0x0DE6, 0x0E50, 0x0ED0, 0x0F20, 0x1040, 0x1090, 0x17E0, 0x1810, 0x1946, 0x19D0, 0x1A80,
    0x1A90, 0x1B50, 0x1BB0, 0x1C40, 0x1C50, 0xA620, 0xA8D0, 0xA900, 0xA9D0, 0xA9F0, 0xAA50, 0xABF0,
    0xFF10,
];

/// Java `Character.digit(c, 10)` for one UTF-16 code unit.
pub fn java_digit(u: u16) -> Option<u32> {
    for &z in DIGIT_ZEROS.iter() {
        if u >= z && u < z + 10 {
            return Some((u - z) as u32);
        }
    }
    None
}

fn parse_integer(units: &[u16], min: i128, max: i128) -> Option<i128> {
    let (neg, digits) = match units.first() {
        Some(&0x2d) => (true, &units[1..]),
        Some(&0x2b) => (false, &units[1..]),
        _ => (false, units),
    };
    if digits.is_empty() {
        return None;
    }
    let mut v: i128 = 0;
    for &u in digits {
        let d = java_digit(u)? as i128;
        v = v * 10 + d;
        if v > max + 1 {
            return None;
        }
    }
    let v = if neg { -v } else { v };
    if v < min || v > max { None } else { Some(v) }
}

/// Java `Long.parseLong` (the `isLong` predicate when it returns `Some`).
pub fn parse_long(units: &[u16]) -> Option<i64> {
    parse_integer(units, i64::MIN as i128, i64::MAX as i128).map(|v| v as i64)
}

/// Java `Integer.parseInt` (the `isInt` predicate when it returns `Some`).
pub fn parse_int(units: &[u16]) -> Option<i32> {
    parse_integer(units, i32::MIN as i128, i32::MAX as i128).map(|v| v as i32)
}

/// Java `Double.parseDouble` (the `isReal` predicate when it returns `Some`).
pub fn parse_java_double(units: &[u16]) -> Option<f64> {
    let mut start = 0;
    let mut end = units.len();
    while start < end && units[start] <= 0x20 {
        start += 1;
    }
    while end > start && units[end - 1] <= 0x20 {
        end -= 1;
    }
    let s = &units[start..end];
    if s.iter().any(|&u| u > 0x7f) {
        return None;
    }
    let s: Vec<u8> = s.iter().map(|&u| u as u8).collect();
    let (neg, body) = match s.first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, &s[..]),
    };
    let sign = |v: f64| if neg { -v } else { v };
    if body == b"NaN" {
        return Some(f64::NAN);
    }
    if body == b"Infinity" {
        return Some(sign(f64::INFINITY));
    }
    if body.len() >= 2 && body[0] == b'0' && (body[1] == b'x' || body[1] == b'X') {
        return parse_hex(&body[2..]).map(sign);
    }
    // decimal: digits [. digits] [e [sign] digits] [fFdD]
    let mut i = 0;
    let mut n_digits = 0;
    while i < body.len() && body[i].is_ascii_digit() {
        i += 1;
        n_digits += 1;
    }
    if i < body.len() && body[i] == b'.' {
        i += 1;
        while i < body.len() && body[i].is_ascii_digit() {
            i += 1;
            n_digits += 1;
        }
    }
    if n_digits == 0 {
        return None;
    }
    let mant_end = i;
    if i < body.len() && (body[i] == b'e' || body[i] == b'E') {
        i += 1;
        if i < body.len() && (body[i] == b'+' || body[i] == b'-') {
            i += 1;
        }
        let d0 = i;
        while i < body.len() && body[i].is_ascii_digit() {
            i += 1;
        }
        if i == d0 {
            return None;
        }
    }
    let num_end = i;
    if i < body.len() && matches!(body[i], b'f' | b'F' | b'd' | b'D') {
        i += 1;
    }
    if i != body.len() {
        return None;
    }
    let _ = mant_end;
    let text = std::str::from_utf8(&body[..num_end]).ok()?;
    let text = if text.starts_with('.') {
        format!("0{text}")
    } else {
        text.to_string()
    };
    let text = text.replace(".e", ".0e").replace(".E", ".0E");
    let v: f64 = if text.ends_with('.') {
        format!("{text}0").parse().ok()?
    } else {
        text.parse().ok()?
    };
    Some(sign(v))
}

fn hex_val(b: u8) -> Option<u32> {
    (b as char).to_digit(16)
}

/// `0x` hex float body after the prefix: `(hex+ .? | hex* . hex+) [pP] [sign] digits [fFdD]`.
fn parse_hex(b: &[u8]) -> Option<f64> {
    let mut i = 0;
    let mut mant = BigUint::zero();
    let mut int_digits = 0;
    let mut frac_digits: i64 = 0;
    while i < b.len() && hex_val(b[i]).is_some() {
        mant = (mant << 4usize) + hex_val(b[i])?;
        i += 1;
        int_digits += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && hex_val(b[i]).is_some() {
            mant = (mant << 4usize) + hex_val(b[i])?;
            i += 1;
            frac_digits += 1;
        }
    }
    if int_digits == 0 && frac_digits == 0 {
        return None;
    }
    if i >= b.len() || (b[i] != b'p' && b[i] != b'P') {
        return None;
    }
    i += 1;
    let mut eneg = false;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        eneg = b[i] == b'-';
        i += 1;
    }
    let d0 = i;
    let mut exp: i64 = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        exp = (exp * 10 + (b[i] - b'0') as i64).min(1_000_000_000);
        i += 1;
    }
    if i == d0 {
        return None;
    }
    if i < b.len() && matches!(b[i], b'f' | b'F' | b'd' | b'D') {
        i += 1;
    }
    if i != b.len() {
        return None;
    }
    let exp = if eneg { -exp } else { exp };
    Some(biguint_scaled_to_f64(&mant, exp - 4 * frac_digits))
}

/// Correctly rounded (half-even) value of `m × 2^e2` as a double.
pub fn biguint_scaled_to_f64(m: &BigUint, e2: i64) -> f64 {
    if m.is_zero() {
        return 0.0;
    }
    let len = m.bits() as i64;
    let top = len - 1 + e2;
    if top > 1023 {
        return f64::INFINITY;
    }
    let lsb = (top - 52).max(-1074);
    let shift = lsb - e2;
    let q: BigUint = if shift <= 0 {
        m << ((-shift) as usize)
    } else {
        let shift_u = shift as u64;
        let q = m >> (shift_u as usize);
        let half = shift_u >= 1 && m.bit(shift_u - 1);
        let sticky = shift_u >= 2 && {
            let mask = (BigUint::one() << ((shift_u - 1) as usize)) - 1u32;
            !(m & mask).is_zero()
        };
        if half && (sticky || q.bit(0)) {
            q + 1u32
        } else {
            q
        }
    };
    let qf = q.to_u64().unwrap_or(u64::MAX) as f64;
    libm::scalbn(qf, lsb as i32)
}

/// Correctly rounded conversion of a big integer to double (Java `BigInteger.doubleValue`).
pub fn bigint_to_f64(v: &BigInt) -> f64 {
    let mag = biguint_scaled_to_f64(v.magnitude(), 0);
    if v.sign() == Sign::Minus { -mag } else { mag }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn formats_basic_doubles() {
        assert_eq!(java_double_to_string(1.0), "1.0");
        assert_eq!(java_double_to_string(-0.0), "-0.0");
        assert_eq!(java_double_to_string(1e7), "1.0E7");
        assert_eq!(java_double_to_string(1e-4), "1.0E-4");
        assert_eq!(java_double_to_string(0.001), "0.001");
        assert_eq!(java_double_to_string(1234567.5), "1234567.5");
        assert_eq!(java_double_to_string(f64::from_bits(1)), "4.9E-324");
        assert_eq!(
            java_double_to_string(9.223372036854776E18),
            "9.223372036854776E18"
        );
        assert_eq!(real_to_string(f64::NEG_INFINITY), "-∞");
    }

    /// `real_to_string_v1` with `_` standing for U+202F.
    fn v1(x: f64) -> String {
        real_to_string_v1(x).replace('\u{202F}', "_")
    }

    #[test]
    fn formats_v1_special_values() {
        assert_eq!(v1(f64::NAN), "NaN");
        assert_eq!(v1(f64::INFINITY), "∞");
        assert_eq!(v1(f64::NEG_INFINITY), "-∞");
        assert_eq!(v1(0.0), "0");
        assert_eq!(v1(-0.0), "-0");
        assert_eq!(v1(5.0), "5");
        assert_eq!(v1(1e-10), "0");
        assert_eq!(v1(-1e-10), "-0");
        assert_eq!(v1(-0.0004), "-0");
        assert_eq!(v1(-0.0005), "-0,001");
        assert_eq!(v1(5e-324), "0");
        assert_eq!(v1(1.5e-3), "0,002");
        assert_eq!(v1(std::f64::consts::PI), "3,142");
        assert_eq!(v1(1.21), "1,21");
        assert_eq!(v1(-0.5), "-0,5");
        assert_eq!(v1(1e3), "1_000");
        assert_eq!(real_to_string_v1(1e3), "1\u{202F}000");
    }

    #[test]
    fn formats_v1_large_values_without_exponent() {
        assert_eq!(v1(1e20), "100_000_000_000_000_000_000");
        assert_eq!(v1(1e22), "10_000_000_000_000_000_000_000");
        assert_eq!(v1(2f64.powi(70)), "1_180_591_620_717_411_300_000");
        assert_eq!(v1(12345678901234567890.0), "12_345_678_901_234_567_000");
        assert_eq!(v1(2.82879384806159e17), "282_879_384_806_159_000");
        assert_eq!(v1(-17179869184.0), "-17_179_869_184");
        assert_eq!(v1(1.3520384766386751e19), "13_520_384_766_386_751_000");
        assert_eq!(v1(123456789.123456), "123_456_789,123");
        assert_eq!(v1(9999999.9995), "10_000_000");
        assert_eq!(v1(999999999999.9995), "1_000_000_000_000");
        let max = v1(f64::MAX);
        assert!(max.starts_with("179_769_313_486_231_570_000_"));
        assert_eq!(max.len(), 309 + 102);
    }

    #[test]
    fn rounds_v1_ties_like_the_oracle() {
        let cases = [
            (0.0005, "0,001"),
            (0.0015, "0,002"),
            (0.0025, "0,003"),
            (0.0035, "0,004"),
            (0.0045, "0,004"),
            (0.0625, "0,062"),
            (0.1875, "0,188"),
            (1.0005, "1"),
            (2.0005, "2,001"),
            (3.0005, "3,001"),
            (9.9995, "9,999"),
            (10.0005, "10,001"),
            (99.9995, "99,999"),
            (100.0005, "100,001"),
            (999.9995, "1_000"),
            (1.0015, "1,002"),
            (0.9995, "1"),
            (0.0009995, "0,001"),
            (0.5225, "0,522"),
            (737913873.1515, "737_913_873,151"),
            (63921357.9815, "63_921_357,981"),
            (8588116.6875, "8_588_116,688"),
            (-2243530591.5625, "-2_243_530_591,562"),
            (-0.0625, "-0,062"),
        ];
        for (x, want) in cases {
            assert_eq!(v1(x), want, "{x:?}");
        }
    }

    #[test]
    fn rounds_v1_shortest_digits_not_exact_value() {
        // The JDK rounds the shortest decimal digits, not the exact binary value.
        let cases = [
            (1125899906976628.8, "1_125_899_906_976_628,8"),
            (140737488376556.3, "140_737_488_376_556,3"),
            (140737488366401.84, "140_737_488_366_401,84"),
            (38369565.3203125, "38_369_565,32"),
            (842708.9994999998, "842_708,999"),
            (-7107.012500000003, "-7_107,013"),
            (183975037.51850003, "183_975_037,519"),
            (26074702842.899696, "26_074_702_842,9"),
            (-996468584.1194999, "-996_468_584,119"),
            (-0.25550000000000017, "-0,256"),
            (-15592.595134782963, "-15_592,595"),
            (0.0009765625, "0,001"),
            (0.0007055336541533815, "0,001"),
            (-0.0007834919129214595, "-0,001"),
            (5.591696898322422e-05, "0"),
            (0.1 + 0.2, "0,3"),
        ];
        for (x, want) in cases {
            assert_eq!(v1(x), want, "{x:?}");
        }
    }

    #[test]
    fn parses_integers() {
        assert_eq!(parse_long(&u("-9223372036854775808")), Some(i64::MIN));
        assert_eq!(parse_long(&u("9223372036854775808")), None);
        assert_eq!(parse_long(&u("+12")), Some(12));
        assert_eq!(parse_long(&u("-")), None);
        assert_eq!(parse_long(&u("١٢")), Some(12));
        assert_eq!(parse_long(&u("000000000000000000000000001")), Some(1));
        assert_eq!(parse_int(&u("2147483648")), None);
        assert_eq!(parse_long(&u(" 12")), None);
    }

    #[test]
    fn rounds_big_to_double() {
        let v: BigInt = "9007199254740993".parse().unwrap();
        assert_eq!(bigint_to_f64(&v), 9007199254740992.0);
        let v: BigInt = "9007199254740995".parse().unwrap();
        assert_eq!(bigint_to_f64(&v), 9007199254740996.0);
        let v: BigInt = "-123".parse().unwrap();
        assert_eq!(bigint_to_f64(&v), -123.0);
    }
}
