//! Number literal values (spec §2.5 "Value").

use crate::ast::NumberValue;

/// Outcome of converting a number token.
pub(crate) struct NumberConversion {
    pub value: NumberValue,
    /// `__` occurs in the text (`MULTIPLE_NUMERIC_SEPARATORS`).
    pub multiple_separators: bool,
    /// Conversion failed (`INVALID_NUMBER`).
    pub invalid: bool,
}

/// Converts the text of a `NUMBER` token, with the folded unary minus if any.
pub(crate) fn convert(text: &str, negative: bool) -> NumberConversion {
    let multiple_separators = text.contains("__");
    let sign = if negative { "-" } else { "" };
    if let Some(body) = text.strip_suffix('L') {
        let cleaned: String = body.chars().filter(|&c| c != '_').collect();
        let (radix, digits) = split_radix(&cleaned);
        return match big_to_decimal(digits, radix) {
            Some(dec) => {
                let value = if negative && dec != "0" {
                    format!("-{dec}")
                } else {
                    dec
                };
                NumberConversion {
                    value: NumberValue::BigInteger(value),
                    multiple_separators,
                    invalid: false,
                }
            }
            None => NumberConversion {
                value: NumberValue::Integer(0),
                multiple_separators,
                invalid: true,
            },
        };
    }
    let (radix, _) = split_radix(text);
    let cleaned: String = text.chars().filter(|&c| c != '_').collect();
    let digits = if radix == 10 {
        cleaned.as_str()
    } else {
        &cleaned[2..]
    };
    if let Ok(v) = i64::from_str_radix(&format!("{sign}{digits}"), radix) {
        return NumberConversion {
            value: NumberValue::Integer(v),
            multiple_separators,
            invalid: false,
        };
    }
    match parse_java_double(&cleaned) {
        Some(v) => NumberConversion {
            value: NumberValue::Real(if negative { -v } else { v }),
            multiple_separators,
            invalid: false,
        },
        None => NumberConversion {
            value: NumberValue::Integer(0),
            multiple_separators,
            invalid: true,
        },
    }
}

/// Radix from a lowercase `0x` / `0b` prefix (tested before `_` removal, spec §2.5).
fn split_radix(s: &str) -> (u32, &str) {
    if let Some(rest) = s.strip_prefix("0x") {
        (16, rest)
    } else if let Some(rest) = s.strip_prefix("0b") {
        (2, rest)
    } else {
        (10, s)
    }
}

/// Arbitrary-precision conversion of `digits` in `radix` to a decimal string.
fn big_to_decimal(digits: &str, radix: u32) -> Option<String> {
    let digits = digits.strip_prefix('+').unwrap_or(digits);
    if digits.is_empty() {
        return None;
    }
    // Little-endian base 10^9 limbs.
    let mut limbs: Vec<u64> = vec![0];
    for c in digits.chars() {
        let d = c.to_digit(radix)? as u64;
        let mut carry = d;
        for limb in limbs.iter_mut() {
            let v = *limb * radix as u64 + carry;
            *limb = v % 1_000_000_000;
            carry = v / 1_000_000_000;
        }
        while carry > 0 {
            limbs.push(carry % 1_000_000_000);
            carry /= 1_000_000_000;
        }
    }
    let mut out = String::new();
    for (i, limb) in limbs.iter().rev().enumerate() {
        if i == 0 {
            out.push_str(&limb.to_string());
        } else {
            out.push_str(&format!("{limb:09}"));
        }
    }
    Some(out)
}

/// Java `Double.parseDouble` syntax for the texts a `NUMBER` token can have (spec §2.5 rule 4).
fn parse_java_double(s: &str) -> Option<f64> {
    let s = s.strip_suffix(['f', 'F', 'd', 'D']).unwrap_or(s);
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return parse_hex_float(hex);
    }
    // Decimal: digits [. digits] [eE [+-] digits]; a trailing `.` is allowed.
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut mantissa_digits = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        mantissa_digits += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            mantissa_digits += 1;
        }
    }
    if mantissa_digits == 0 {
        return None;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return None;
        }
    }
    if i != bytes.len() {
        return None;
    }
    s.parse::<f64>().ok()
}

/// Hexadecimal floating literal body (after `0x`): hexdigits [. hexdigits] pP [+-] digits.
fn parse_hex_float(s: &str) -> Option<f64> {
    let p = s.find(['p', 'P'])?;
    let (mant, exp) = (&s[..p], &s[p + 1..]);
    let exp: i32 = {
        let digits = exp.strip_prefix(['+', '-']).unwrap_or(exp);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        exp.parse().unwrap_or(if exp.starts_with('-') {
            i32::MIN / 2
        } else {
            i32::MAX / 2
        })
    };
    let (int_part, frac_part) = match mant.find('.') {
        Some(d) => (&mant[..d], &mant[d + 1..]),
        None => (mant, ""),
    };
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    let mut value = 0f64;
    for c in int_part.chars() {
        value = value * 16.0 + c.to_digit(16)? as f64;
    }
    let mut scale = 1.0 / 16.0;
    for c in frac_part.chars() {
        value += c.to_digit(16)? as f64 * scale;
        scale /= 16.0;
    }
    Some(value * 2f64.powi(exp))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn val(s: &str) -> NumberValue {
        let c = convert(s, false);
        assert!(!c.invalid, "{s} should be valid");
        c.value
    }

    fn invalid(s: &str) -> bool {
        convert(s, false).invalid
    }

    #[test]
    fn integers_and_reals() {
        assert_eq!(val("12"), NumberValue::Integer(12));
        assert_eq!(val("010"), NumberValue::Integer(10));
        assert_eq!(val("0xFF"), NumberValue::Integer(255));
        assert_eq!(val("0x_FF"), NumberValue::Integer(255));
        assert_eq!(val("0b101"), NumberValue::Integer(5));
        assert_eq!(val("1_000.5"), NumberValue::Real(1000.5));
        assert_eq!(val("1."), NumberValue::Real(1.0));
        assert_eq!(val("12f"), NumberValue::Real(12.0));
        assert_eq!(val("0x1.8p1"), NumberValue::Real(3.0));
        assert_eq!(val("1e-5"), NumberValue::Real(1e-5));
        assert_eq!(
            val("9223372036854775808"),
            NumberValue::Real(9.223372036854776E18)
        );
        assert_eq!(
            convert("9223372036854775808", true).value,
            NumberValue::Integer(i64::MIN)
        );
        assert_eq!(val("12L"), NumberValue::BigInteger("12".into()));
        assert_eq!(
            val("0xFFFFFFFFFFFFFFFFFFL"),
            NumberValue::BigInteger("4722366482869645213695".into())
        );
    }

    #[test]
    fn invalid_numbers() {
        for s in [
            "12345r",
            "0b011001711",
            "0b",
            "0x",
            "0xeazblqzd",
            "0xffxff",
            "0b101.010",
            "0_x_ff",
            "12l",
            "0X10",
            "12.class",
        ] {
            assert!(invalid(s), "{s} should be invalid");
        }
        assert!(invalid("0x8000000000000000"));
        assert!(convert("1__0", false).multiple_separators);
    }
}
