//! Conversion to text (semantics §5): the internal `string` rendering, the `export` (debug)
//! rendering and the built-in `string(x)` function, with their operation charges
//! (operations §3.2) and the 2^25 code-unit cap.

use std::collections::HashSet;

use num_bigint::BigInt;
use num_traits::Signed;

use crate::ctx::{Host, log_error};
use crate::error::{ErrorCode, RuntimeError};
use crate::lstr::{LStr, push_str};
use crate::numfmt::{real_to_string, real_to_string_v1};
use crate::value::{Bounds, Value};

/// Maximum length of a string built by concatenation helpers, `join`, `string`, JSON.
pub const MAX_STRING_LENGTH: usize = 1 << 25;

/// Characters compared or copied per operation (string equality, built strings): nothing
/// below this length.
pub const STRING_CHARS_PER_OPERATION: usize = 64;

/// Work on `len` characters (compared, copied, scanned): `C(⌊len / 64⌋)`, nothing (not even a
/// limit check) below 64 (operations §3.2).
pub fn string_ops(ctx: &mut crate::ctx::Ctx, len: usize) -> Result<(), RuntimeError> {
    let n = len / STRING_CHARS_PER_OPERATION;
    if n > 0 {
        ctx.charge(n as i64)?;
    }
    Ok(())
}

/// Operations of a strict string equality: only two distinct string objects of the same
/// length are compared, `⌊len / 64⌋` (operations §3.2).
pub fn string_equals_cost(a: &LStr, b: &LStr) -> usize {
    if a.len() == b.len() && !a.same_object(b) {
        a.len() / STRING_CHARS_PER_OPERATION
    } else {
        0
    }
}

/// Rendering mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Internal `string`: top-level strings raw, object field values raw.
    Text,
    /// `export`: strings quoted (no escaping).
    Export,
}

/// The `OUT_OF_MEMORY` raised when a built string exceeds [`MAX_STRING_LENGTH`].
pub fn string_too_long(len: usize) -> RuntimeError {
    // Spec §2.6.2: "exceeding it logs a warning line and throws OUT_OF_MEMORY" (oracle
    // wording).
    let _ = len;
    RuntimeError::out_of_memory(Some(format!(
        "Chaîne trop longue : plus de {MAX_STRING_LENGTH} caractères"
    )))
}

/// Internal `string(v)` (top-level strings returned raw).
pub fn to_lstr(h: &mut dyn Host, v: &Value) -> Result<LStr, RuntimeError> {
    if let Value::Str(s) = v {
        return Ok(s.clone());
    }
    render(h, v, Mode::Text)
}

/// `export(v)` (strings quoted).
pub fn export(h: &mut dyn Host, v: &Value) -> Result<LStr, RuntimeError> {
    render(h, v, Mode::Export)
}

/// The built-in `string(x)` function (stdlib §2.1): a string unchanged, otherwise v4+ the
/// export rendering (v1–3: the internal one).
pub fn string_function(h: &mut dyn Host, v: &Value) -> Result<LStr, RuntimeError> {
    if let Value::Str(s) = v {
        return Ok(s.clone());
    }
    if h.ctx().v(4) {
        export(h, v)
    } else {
        to_lstr(h, v)
    }
}

/// Renders a value in the given mode.
pub fn render(h: &mut dyn Host, v: &Value, mode: Mode) -> Result<LStr, RuntimeError> {
    let mut buf = Vec::new();
    let mut visited = HashSet::new();
    if let Some(id) = v.identity()
        && !matches!(v, Value::Map(_))
        && v.is_container()
    {
        visited.insert(id);
    }
    render_into(h, v, mode, &mut buf, &mut visited)?;
    if buf.len() > MAX_STRING_LENGTH && v.is_container() {
        return Err(string_too_long(buf.len()));
    }
    Ok(LStr::from_units(buf))
}

/// Integer rendering (`Long.toString`), charging `C(3)`.
pub fn int_to_string(h: &mut dyn Host, i: i64) -> Result<String, RuntimeError> {
    h.ctx().charge(3)?;
    Ok(i.to_string())
}

/// Real rendering, charging `U(3)` (v1: the fr_FR `DecimalFormat` form, legacy spec §5.1).
pub fn real_to_lstring(h: &mut dyn Host, r: f64) -> String {
    let ctx = h.ctx();
    ctx.charge_unchecked(3);
    if ctx.version.0 == 1 {
        real_to_string_v1(r)
    } else {
        real_to_string(r)
    }
}

/// Java `BigInteger.bitLength()` (two's complement, sign excluded).
pub fn java_bit_length(b: &BigInt) -> u64 {
    if b.is_negative() {
        let m: BigInt = -b - 1;
        m.bits()
    } else {
        b.bits()
    }
}

/// Big integer rendering (semantics §5.2): full form up to 66 bits, otherwise
/// `head...tail`. Charges `U(10)`, plus `U(100 + bits / 128)` when cropped, plus on the
/// value's first cropped rendering `U(max(0, bits·⌊√bits⌋ / 4096 − bits / 128))` (the
/// leading digits cost a division the size of the number; the text is then kept).
pub fn big_to_string(h: &mut dyn Host, big: &crate::value::BigValue) -> String {
    h.ctx().charge_unchecked(10);
    let b = &big.value;
    let bits = java_bit_length(b);
    if (bits as f64) <= 20.0 / crate::jmath::log10(2.0) {
        return b.to_string();
    }
    let bits = bits as i64;
    h.ctx().charge_unchecked(100 + bits / 128);
    if let Some(s) = big.cropped() {
        return s.to_owned();
    }
    let root = (bits as f64).sqrt() as i64;
    h.ctx()
        .charge_unchecked((bits * root / 4096 - bits / 128).max(0));
    let digits = (bits as f64 * crate::jmath::log10(2.0)).floor() as i64;
    let scale = BigInt::from(10u32).pow((digits - 10).max(0) as u32);
    let head_full = (b / &scale).to_string();
    let head_len = if b.is_negative() { 11 } else { 10 };
    let head: String = head_full.chars().take(head_len).collect();
    let tail_mod = b.abs() % BigInt::from(10_000_000_000u64);
    big.set_cropped(format!("{head}...{:0>10}", tail_mod.to_string()))
        .to_owned()
}

fn check_visited(v: &Value, visited: &mut HashSet<usize>, buf: &mut Vec<u16>) -> bool {
    if let Some(id) = v.identity()
        && v.is_container()
    {
        if visited.contains(&id) {
            push_str(buf, "<...>");
            return true;
        }
        visited.insert(id);
    }
    false
}

/// Renders an element / key / value / field: `<...>` if already visited.
fn render_child(
    h: &mut dyn Host,
    v: &Value,
    mode: Mode,
    buf: &mut Vec<u16>,
    visited: &mut HashSet<usize>,
) -> Result<(), RuntimeError> {
    if check_visited(v, visited, buf) {
        return Ok(());
    }
    render_into(h, v, mode, buf, visited)
}

fn check_cap(buf: &[u16]) -> Result<(), RuntimeError> {
    if buf.len() > MAX_STRING_LENGTH {
        return Err(string_too_long(buf.len()));
    }
    Ok(())
}

fn render_into(
    h: &mut dyn Host,
    v: &Value,
    mode: Mode,
    buf: &mut Vec<u16>,
    visited: &mut HashSet<usize>,
) -> Result<(), RuntimeError> {
    // A container's text is a string built on its own (operations §3.2): its length is
    // billed when it is complete, nested containers first.
    let start = buf.len();
    match v {
        Value::Null => push_str(buf, "null"),
        Value::Bool(b) => push_str(buf, if *b { "true" } else { "false" }),
        Value::Int(i) => {
            let s = int_to_string(h, *i)?;
            push_str(buf, &s);
        }
        Value::Real(r) => {
            let s = real_to_lstring(h, *r);
            push_str(buf, &s);
        }
        Value::Big(b) => {
            let s = big_to_string(h, b);
            push_str(buf, &s);
        }
        Value::Str(s) => {
            if mode == Mode::Export {
                buf.push(b'"' as u16);
                buf.extend_from_slice(s.units());
                buf.push(b'"' as u16);
            } else {
                buf.extend_from_slice(s.units());
            }
        }
        Value::Array(a) => {
            let items = a.to_vec();
            h.ctx().charge(1 + 2 * items.len() as i64)?;
            buf.push(b'[' as u16);
            for (i, e) in items.iter().enumerate() {
                if i > 0 {
                    push_str(buf, ", ");
                }
                render_child(h, e, Mode::Export, buf, visited)?;
                check_cap(buf)?;
            }
            buf.push(b']' as u16);
        }
        // Legacy spec §3.8: `[v, …]` when the keys are 0..n−1 in order, else `[k : v, …]`;
        // keys and values follow the mode (raw in the internal form).
        Value::Legacy(a) => {
            let entries = a.entries();
            h.ctx().charge(1 + 2 * entries.len() as i64)?;
            let in_order = a.is_in_order();
            buf.push(b'[' as u16);
            for (i, (k, val)) in entries.iter().enumerate() {
                if i > 0 {
                    push_str(buf, ", ");
                }
                if !in_order {
                    render_child(h, k, mode, buf, visited)?;
                    push_str(buf, " : ");
                }
                render_child(h, val, mode, buf, visited)?;
                check_cap(buf)?;
            }
            buf.push(b']' as u16);
        }
        Value::Map(m) => {
            let entries = m.entries();
            h.ctx().charge(1 + 2 * entries.len() as i64)?;
            if entries.is_empty() {
                push_str(buf, "[:]");
            } else {
                buf.push(b'[' as u16);
                for (i, (k, val)) in entries.iter().enumerate() {
                    if i > 0 {
                        push_str(buf, ", ");
                    }
                    render_child(h, k, Mode::Export, buf, visited)?;
                    push_str(buf, " : ");
                    render_child(h, val, Mode::Export, buf, visited)?;
                    check_cap(buf)?;
                }
                buf.push(b']' as u16);
            }
        }
        Value::Set(s) => {
            let items = s.values();
            h.ctx().charge(1)?;
            buf.push(b'<' as u16);
            for (i, e) in items.iter().enumerate() {
                if i > 0 {
                    push_str(buf, ", ");
                }
                render_child(h, e, Mode::Export, buf, visited)?;
                check_cap(buf)?;
            }
            buf.push(b'>' as u16);
        }
        // Oracle: `C(1)`, then the bounds render like numbers (integer `C(3)`, real `U(3)`,
        // infinite real bounds included): `[1..[` costs 4, `[1.0..[` 7.
        Value::Interval(iv) => {
            h.ctx().charge(1)?;
            match iv.bounds {
                Bounds::Int(f, t) => {
                    buf.push(if iv.left_closed { b'[' } else { b']' } as u16);
                    if f == i64::MIN {
                        push_str(buf, "-∞");
                    } else {
                        push_str(buf, &int_to_string(h, f)?);
                    }
                    push_str(buf, "..");
                    if t == i64::MAX {
                        push_str(buf, "∞");
                    } else {
                        push_str(buf, &int_to_string(h, t)?);
                    }
                    buf.push(if iv.right_closed { b']' } else { b'[' } as u16);
                }
                Bounds::Real(f, t) => {
                    if iv.is_empty() {
                        push_str(buf, "[..]");
                    } else {
                        buf.push(if iv.left_closed { b'[' } else { b']' } as u16);
                        push_str(buf, &real_to_lstring(h, f));
                        push_str(buf, "..");
                        push_str(buf, &real_to_lstring(h, t));
                        buf.push(if iv.right_closed { b']' } else { b'[' } as u16);
                    }
                }
            }
        }
        Value::Object(o) => {
            let fields = o.fields();
            h.ctx().charge(1 + 2 * fields.len() as i64)?;
            buf.push(b'{' as u16);
            for (i, (name, field)) in fields.iter().enumerate() {
                if i > 0 {
                    push_str(buf, ", ");
                }
                buf.extend_from_slice(name.units());
                push_str(buf, ": ");
                render_child(h, &field.value, mode, buf, visited)?;
                check_cap(buf)?;
            }
            buf.push(b'}' as u16);
        }
        Value::Instance(inst) => {
            if let Some(res) = h.call_string_method(v)? {
                if let Value::Str(s) = res {
                    buf.extend_from_slice(s.units());
                    return Ok(());
                }
                log_error(
                    h,
                    ErrorCode::StringMethodMustReturnString,
                    &[Value::from(&*inst.class.name)],
                )?;
            }
            let decls = inst.class.all_fields();
            let values = inst.values();
            h.ctx().charge(1 + 2 * values.len() as i64)?;
            push_str(buf, &inst.class.name);
            push_str(buf, " {");
            for (i, (d, val)) in decls.iter().zip(values.iter()).enumerate() {
                if i > 0 {
                    push_str(buf, ", ");
                }
                push_str(buf, &d.name);
                push_str(buf, ": ");
                render_child(h, val, mode, buf, visited)?;
                check_cap(buf)?;
            }
            buf.push(b'}' as u16);
        }
        Value::Class(c) => {
            push_str(buf, "<class ");
            push_str(buf, &c.name);
            buf.push(b'>' as u16);
        }
        Value::Function(f) => push_str(buf, &f.display_name()),
    }
    if matches!(
        v,
        Value::Array(_)
            | Value::Legacy(_)
            | Value::Map(_)
            | Value::Set(_)
            | Value::Object(_)
            | Value::Instance(_)
    ) {
        string_ops(h.ctx(), buf.len() - start)?;
    }
    Ok(())
}
