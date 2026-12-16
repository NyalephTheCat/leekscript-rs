//! String functions (stdlib §4; charges operations §3.9). Indices and lengths are UTF-16
//! code units; non-string string arguments are converted with *to-string*.

use crate::ctx::Host;
use crate::error::RuntimeError;
use crate::lstr::LStr;
use crate::value::Value;

use super::{int_param, str_param};

/// Charge of a substring copying `copied` code units (operations §3.9, LeekScript 0f6156d):
/// 4 to make the string, a quarter per copied unit. An invalid call (null) pays the 4 only.
fn substring_cost(copied: i64) -> i64 {
    4 + copied / 4
}

/// Charge of each part a `split` produces (LeekScript 0f6156d): the string and its array slot.
const SPLIT_PART_COST: i64 = 30;

/// `startsWith` / `endsWith` charge: only the prefix (suffix) is compared, `1 + min(L, m)`.
fn prefix_cost(l: usize, m: usize) -> i64 {
    1 + l.min(m) as i64
}

/// `toLower` / `toUpper` charge: `1 + L` plus 8 per unit above U+007F (Unicode case tables).
fn case_cost(units: &[u16]) -> i64 {
    let wide = units.iter().filter(|&&u| u > 0x7F).count() as i64;
    1 + units.len() as i64 + 8 * wide
}

/// `search(L, m)` charge helper: 1 if `m = 0` or `m > L`, else `1 + ⌊(L − m + 1)·m / 10⌋`.
pub fn search_cost(l: usize, m: usize) -> i64 {
    if m == 0 || m > l {
        1
    } else {
        1 + ((l - m + 1) as i64 * m as i64) / 10
    }
}

fn find(hay: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return if from <= hay.len() { Some(from) } else { None };
    }
    if needle.len() > hay.len() {
        return None;
    }
    (from..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}

/// `length(s)`: `C(1)` dynamic.
pub fn length(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = str_param(h, args, 0)?;
    h.ctx().charge(1)?;
    Ok(Value::Int(s.len() as i64))
}

/// `charAt(s, i)`: one code unit, null out of range.
pub fn char_at(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = str_param(h, args, 0)?;
    let Some(i) = int_param(h, args, 1)? else {
        // Oracle: a v5 null index yields the default of the return type, `""`.
        return Ok(Value::from(""));
    };
    if i < 0 || i as u64 >= s.len() as u64 {
        return Ok(Value::Null);
    }
    Ok(Value::Str(LStr::from_slice(
        &s.units()[i as usize..i as usize + 1],
    )))
}

/// `substring(s, start[, length])` — the third argument is a length.
pub fn substring(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = str_param(h, args, 0)?;
    let Some(start) = int_param(h, args, 1)? else {
        // Oracle: a v5 null argument yields the default of the return type, `""`.
        return Ok(Value::from(""));
    };
    let l = s.len() as i64;
    if args.len() < 3 {
        let valid = start >= 0 && start < l;
        h.ctx()
            .charge(substring_cost(if valid { l - start } else { 0 }))?;
        if !valid {
            return Ok(Value::Null);
        }
        // Java `substring` answers the string itself when it keeps all of it.
        if start == 0 {
            return Ok(Value::Str(s));
        }
        return Ok(Value::Str(LStr::from_slice(&s.units()[start as usize..])));
    }
    let Some(len) = int_param(h, args, 2)? else {
        return Ok(Value::from(""));
    };
    // Oracle (bcc97d9): up to v4 the length is an int (32 bits).
    let len = if h.ctx().v(5) { len } else { len as i32 as i64 };
    let valid = start >= 0 && start < l && len >= 0 && start as i128 + len as i128 <= l as i128;
    h.ctx()
        .charge(substring_cost(if valid { len } else { 0 }))?;
    if !valid {
        return Ok(Value::Null);
    }
    if start == 0 && len == l {
        return Ok(Value::Str(s));
    }
    Ok(Value::Str(LStr::from_slice(
        &s.units()[start as usize..(start + len) as usize],
    )))
}

/// `replace(s, search, replacement)`: literal, all occurrences.
pub fn replace(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = str_param(h, args, 0)?;
    let a = str_param(h, args, 1)?;
    let b = str_param(h, args, 2)?;
    let l = s.len();
    h.ctx()
        .charge((l as i64 * b.len().max(1) as i64).max(1) + search_cost(l, a.len()))?;
    // Java `String.replace` answers the string itself when the target does not occur.
    if !a.is_empty() && !s.units().windows(a.len()).any(|w| w == a.units()) {
        return Ok(Value::Str(s));
    }
    let (s, a, b) = (s.units(), a.units(), b.units());
    let mut out = Vec::with_capacity(s.len());
    if a.is_empty() {
        for &u in s {
            out.extend_from_slice(b);
            out.push(u);
        }
        out.extend_from_slice(b);
    } else {
        let mut i = 0;
        while i < s.len() {
            if s[i..].starts_with(a) {
                out.extend_from_slice(b);
                i += a.len();
            } else {
                out.push(s[i]);
                i += 1;
            }
        }
    }
    Ok(Value::Str(LStr::from_units(out)))
}

/// `indexOf(s, needle[, from])`: `from` clamped to `[0, length]`.
pub fn index_of(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = str_param(h, args, 0)?;
    let n = str_param(h, args, 1)?;
    let from = if args.len() > 2 {
        match int_param(h, args, 2)? {
            Some(f) => f.clamp(0, s.len() as i64) as usize,
            None => return Ok(Value::Int(0)),
        }
    } else {
        0
    };
    h.ctx().charge(search_cost(s.len() - from, n.len()))?;
    Ok(Value::Int(
        find(s.units(), n.units(), from).map_or(-1, |i| i as i64),
    ))
}

/// `contains(s, needle)`.
pub fn contains(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = str_param(h, args, 0)?;
    let n = str_param(h, args, 1)?;
    h.ctx().charge(search_cost(s.len(), n.len()))?;
    Ok(Value::Bool(find(s.units(), n.units(), 0).is_some()))
}

/// `startsWith(s, prefix)`: `C(1 + min(L, m))`.
pub fn starts_with(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = str_param(h, args, 0)?;
    let p = str_param(h, args, 1)?;
    h.ctx().charge(prefix_cost(s.len(), p.len()))?;
    Ok(Value::Bool(s.units().starts_with(p.units())))
}

/// `endsWith(s, suffix)`: `C(1 + min(L, m))`.
pub fn ends_with(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = str_param(h, args, 0)?;
    let p = str_param(h, args, 1)?;
    h.ctx().charge(prefix_cost(s.len(), p.len()))?;
    Ok(Value::Bool(s.units().ends_with(p.units())))
}

/// Java `String.split` with a literal delimiter and a limit.
pub fn java_split(s: &[u16], d: &[u16], limit: i32) -> Vec<Vec<u16>> {
    let mut list: Vec<Vec<u16>> = Vec::new();
    let mut index = 0usize;
    let limited = limit > 0;
    // Match positions (start, end), non-overlapping, left to right.
    let mut matches = Vec::new();
    if d.is_empty() {
        for p in 0..=s.len() {
            matches.push((p, p));
        }
    } else {
        let mut i = 0;
        while let Some(p) = find(s, d, i) {
            matches.push((p, p + d.len()));
            i = p + d.len();
        }
    }
    for (start, end) in matches {
        if !limited || (list.len() as i64) < limit as i64 - 1 {
            if index == 0 && start == 0 && start == end {
                continue;
            }
            list.push(s[index..start].to_vec());
            index = end;
        } else if list.len() as i64 == limit as i64 - 1 {
            list.push(s[index..].to_vec());
            index = end;
        }
    }
    if index == 0 {
        return vec![s.to_vec()];
    }
    if !limited || (list.len() as i64) < limit as i64 {
        list.push(s[index.min(s.len())..].to_vec());
    }
    if limit == 0 {
        while list.last().is_some_and(Vec::is_empty) {
            list.pop();
        }
    }
    list
}

/// `split(s, delimiter[, limit])`: default limit 0 in v4, −1 in v5.
pub fn split(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = str_param(h, args, 0)?;
    let d = str_param(h, args, 1)?;
    let limit = if args.len() > 2 {
        match int_param(h, args, 2)? {
            Some(l) => l as i32,
            None => return super::empty_array(h),
        }
    } else if h.ctx().v(5) {
        -1
    } else {
        0
    };
    let l = s.len();
    h.ctx()
        .charge((1 + l as i64).max(search_cost(l, d.len())))?;
    let parts = java_split(s.units(), d.units(), limit);
    h.ctx().charge(SPLIT_PART_COST * parts.len() as i64)?;
    let items: Vec<Value> = parts
        .into_iter()
        .map(|p| Value::Str(LStr::from_units(p)))
        .collect();
    crate::legacy::list(h, items)
}

fn map_case(units: &[u16], upper: bool) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut Vec<u16>| {
        if !run.is_empty() {
            let m = if upper {
                run.to_uppercase()
            } else {
                run.to_lowercase()
            };
            out.extend(m.encode_utf16());
            run.clear();
        }
    };
    for r in char::decode_utf16(units.iter().copied()) {
        match r {
            Ok(c) => run.push(c),
            Err(e) => {
                flush(&mut run, &mut out);
                out.push(e.unpaired_surrogate());
            }
        }
    }
    flush(&mut run, &mut out);
    out
}

/// `toLower(s)` (full Unicode root-locale mapping): `C(1 + L + 8·wide)`.
pub fn to_lower(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = str_param(h, args, 0)?;
    h.ctx().charge(case_cost(s.units()))?;
    Ok(Value::Str(same_or(s, map_case_of(false))))
}

/// `toUpper(s)`: `C(1 + L + 8·wide)`.
pub fn to_upper(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = str_param(h, args, 0)?;
    h.ctx().charge(case_cost(s.units()))?;
    Ok(Value::Str(same_or(s, map_case_of(true))))
}

/// Case mapping as a function of the units.
fn map_case_of(upper: bool) -> impl Fn(&[u16]) -> Vec<u16> {
    move |u| map_case(u, upper)
}

/// The string itself when `f` leaves it unchanged (Java answers the same object then), else
/// the new string.
fn same_or(s: LStr, f: impl Fn(&[u16]) -> Vec<u16>) -> LStr {
    let out = f(s.units());
    if out.as_slice() == s.units() {
        s
    } else {
        LStr::from_units(out)
    }
}

/// `trim(s)`: removes leading/trailing code units ≤ U+0020; `C(⌊L / 64⌋)`.
pub fn trim(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = str_param(h, args, 0)?;
    crate::render::string_ops(h.ctx(), s.len())?;
    let u = s.units();
    let mut a = 0;
    let mut b = u.len();
    while a < b && u[a] <= 0x20 {
        a += 1;
    }
    while b > a && u[b - 1] <= 0x20 {
        b -= 1;
    }
    if a == 0 && b == u.len() {
        return Ok(Value::Str(s));
    }
    Ok(Value::Str(LStr::from_slice(&u[a..b])))
}

fn code_point_at(u: &[u16], i: usize) -> i64 {
    let hi = u[i];
    if (0xD800..0xDC00).contains(&hi)
        && let Some(&lo) = u.get(i + 1)
        && (0xDC00..0xE000).contains(&lo)
    {
        return 0x10000 + (((hi as i64) - 0xD800) << 10) + ((lo as i64) - 0xDC00);
    }
    hi as i64
}

/// `codePointAt(s[, i])`: 0 out of range or for an empty string.
pub fn code_point_at_fn(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = str_param(h, args, 0)?;
    let i = if args.len() > 1 {
        match int_param(h, args, 1)? {
            Some(i) => i,
            None => return Ok(Value::Int(0)),
        }
    } else {
        0
    };
    if i < 0 || i as u64 >= s.len() as u64 {
        return Ok(Value::Int(0));
    }
    Ok(Value::Int(code_point_at(s.units(), i as usize)))
}

/// `fromCodePoint(c)`: null for negatives, > 0x10FFFF or surrogates.
pub fn from_code_point(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(c) = int_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    if !(0..=0x10FFFF).contains(&c) || (0xD800..=0xDFFF).contains(&c) {
        return Ok(Value::Null);
    }
    let ch = char::from_u32(c as u32).unwrap_or('\0');
    let mut buf = [0u16; 2];
    Ok(Value::Str(LStr::from_slice(ch.encode_utf16(&mut buf))))
}
