//! Container access (semantics §7, operations §3.2): indexing, element writes, slices,
//! object fields, and iteration cursors for `foreach` with fail-fast detection of structural
//! modifications (semantics §6.3).

use std::rc::Rc;

use crate::convert::{int32, longint, real, trunc};
use crate::ctx::{Host, log_error};
use crate::error::{ErrorCode, RuntimeError};
use crate::lstr::LStr;
use crate::render::to_lstr;
use crate::value::{Array, Bounds, Interval, Map, Object, Set, Value};

fn oob(h: &mut dyn Host, index: i64, size: usize) -> Result<(), RuntimeError> {
    log_error(
        h,
        ErrorCode::ArrayOutOfBound,
        // Oracle: these parameters are Java numbers rendered without charge (`pop([])`
        // costs exactly its static cost + 10 000); passing them as text keeps them free.
        &[
            Value::from(index.to_string().as_str()),
            Value::from(size.to_string().as_str()),
        ],
    )
}

/// `a[i]` read (semantics §7.1): `U(1)`; `n = longint(i)`, negative from the end, out of range
/// logs `ARRAY_OUT_OF_BOUND(n, size)` and yields null.
pub fn array_get(h: &mut dyn Host, a: &Array, index: &Value) -> Result<Value, RuntimeError> {
    h.ctx().charge_unchecked(1);
    let mut n = longint(h.ctx(), index)?;
    let size = a.len();
    if n < 0 {
        n = n.wrapping_add(size as i64);
    }
    if n < 0 || n as u64 >= size as u64 {
        oob(h, n, size)?;
        return Ok(Value::Null);
    }
    Ok(a.get(n as usize).unwrap_or_default())
}

/// Resolves a write index (`integer(i)`, i32 truncation, negative from the end). `Ok(None)`
/// after logging (non-strict) when out of range; fatal in strict mode.
pub fn array_write_index(
    h: &mut dyn Host,
    a: &Array,
    index: &Value,
) -> Result<Option<usize>, RuntimeError> {
    h.ctx().charge_unchecked(2);
    let mut n = int32(h.ctx(), index)? as i64;
    let size = a.len();
    if n < 0 {
        n += size as i64;
    }
    if n < 0 || n as u64 >= size as u64 {
        if h.ctx().strict {
            return Err(RuntimeError::with_params(
                ErrorCode::ArrayOutOfBound,
                vec![n.to_string(), size.to_string()],
            ));
        }
        oob(h, n, size)?;
        return Ok(None);
    }
    Ok(Some(n as usize))
}

/// `a[i] = v` (semantics §7.1): `U(2)`; yields `v`, or null when the index is invalid
/// (non-strict; strict mode: fatal `ARRAY_OUT_OF_BOUND`).
pub fn array_set(
    h: &mut dyn Host,
    a: &Array,
    index: &Value,
    v: Value,
) -> Result<Value, RuntimeError> {
    match array_write_index(h, a, index)? {
        Some(i) => {
            a.set(i, v.clone());
            Ok(v)
        }
        None => Ok(Value::Null),
    }
}

/// `m[k]` read: `U(2)`; null when absent (v5 strict: fatal `MAP_KEY_NOT_FOUND`).
pub fn map_get(h: &mut dyn Host, m: &Map, key: &Value) -> Result<Value, RuntimeError> {
    h.ctx().charge_unchecked(2);
    match m.get(key) {
        Some(v) => Ok(v),
        None => {
            let ctx = h.ctx();
            if ctx.v(5) && ctx.strict {
                return Err(RuntimeError::new(ErrorCode::MapKeyNotFound));
            }
            Ok(Value::Null)
        }
    }
}

/// `m[k] = v`: `U(3)`; inserts at the end or replaces in place; yields `v`.
pub fn map_set(h: &mut dyn Host, m: &Map, key: Value, v: Value) -> Result<Value, RuntimeError> {
    h.ctx().charge_unchecked(3);
    m.insert(key, v.clone())?;
    Ok(v)
}

/// `s[i]` on a string: `C(1)`.
///
// The specification only gives the charge (operations §3.2, `AI.java:3840-3846`). Behaviour
// chosen: `longint` index, negative from the end, out of range → null without logging
// (like `charAt`).
pub fn string_get(h: &mut dyn Host, s: &LStr, index: &Value) -> Result<Value, RuntimeError> {
    h.ctx().charge(1)?;
    let mut n = longint(h.ctx(), index)?;
    if n < 0 {
        n = n.wrapping_add(s.len() as i64);
    }
    if n < 0 || n as u64 >= s.len() as u64 {
        return Ok(Value::Null);
    }
    Ok(Value::Str(LStr::from_slice(
        &s.units()[n as usize..n as usize + 1],
    )))
}

/// Reads field `string(key)` of an anonymous object (`o[key]`, `C(1)`); a missing field logs
/// `UNKNOWN_FIELD(object, field)` and yields null.
pub fn object_index(h: &mut dyn Host, o: &Rc<Object>, key: &Value) -> Result<Value, RuntimeError> {
    h.ctx().charge(1)?;
    let name = to_lstr(h, key)?;
    object_get(h, o, &name)
}

/// `o.f` on an anonymous object: missing field logs `UNKNOWN_FIELD(Object, f)`, null.
pub fn object_get(h: &mut dyn Host, o: &Rc<Object>, name: &LStr) -> Result<Value, RuntimeError> {
    match o.get(name) {
        Some(v) => Ok(v),
        None => {
            log_error(
                h,
                ErrorCode::UnknownField,
                &[Value::from("Object"), Value::Str(name.clone())],
            )?;
            Ok(Value::Null)
        }
    }
}

/// `o.f = v` on an anonymous object: creates the field (box `C(1)`, RAM +2) when absent;
/// a final field logs `CANNOT_ASSIGN_FINAL_FIELD` and yields null.
pub fn object_set(
    h: &mut dyn Host,
    o: &Rc<Object>,
    name: LStr,
    v: Value,
) -> Result<Value, RuntimeError> {
    if let Some(f) = o.field(&name)
        && f.is_final
    {
        log_error(
            h,
            ErrorCode::CannotAssignFinalField,
            &[Value::from("Object"), Value::Str(name)],
        )?;
        return Ok(Value::Null);
    }
    if !o.has(&name) {
        h.ctx().charge(1)?;
    }
    o.set(name, v.clone())?;
    Ok(v)
}

/// Generic `c[k]` read for arrays, maps, strings and anonymous objects; anything else (except
/// class instances and class values, which the interpreter resolves itself) logs
/// `VALUE_IS_NOT_AN_ARRAY(value)` and yields null.
pub fn index_get(h: &mut dyn Host, c: &Value, key: &Value) -> Result<Value, RuntimeError> {
    match c {
        Value::Array(a) => array_get(h, a, key),
        Value::Legacy(a) => crate::legacy::get(h.ctx(), a, key),
        Value::Map(m) => map_get(h, m, key),
        // Oracle: v1 reads null from a string (literal or variable), without charge.
        Value::Str(_) if h.ctx().version.0 == 1 => Ok(Value::Null),
        Value::Str(s) => string_get(h, s, key),
        Value::Object(o) => object_index(h, o, key),
        // Legacy spec §3.2: indexing a non-container is silent in v1–2.
        _ if !h.ctx().v(3) => Ok(Value::Null),
        _ => {
            log_error(h, ErrorCode::ValueIsNotAnArray, std::slice::from_ref(c))?;
            Ok(Value::Null)
        }
    }
}

/// Slice parameters `start:end:stride` resolved against `size` (semantics §7.1 slices).
/// Returns the list of indices taken.
pub fn slice_indices(
    h: &mut dyn Host,
    size: usize,
    start: &Value,
    end: &Value,
    stride: &Value,
) -> Result<Vec<usize>, RuntimeError> {
    let mut k = if stride.is_null() {
        1
    } else {
        longint(h.ctx(), stride)?
    };
    if k == 0 {
        k = 1;
    }
    if !h.ctx().v(5) {
        // Oracle (upstream c0918bf): up to v4 the stride is converted to int, and one that
        // becomes 0 (2^32) is an unknown error.
        k = i64::from(k as i32);
        if k == 0 {
            return Err(RuntimeError::new(ErrorCode::UnknownError));
        }
    }
    let size = size as i64;
    let s = if start.is_null() {
        if k > 0 { 0 } else { size - 1 }
    } else {
        let mut s = int32(h.ctx(), start)? as i64;
        if s < 0 {
            s += size;
        }
        if k > 0 { s.max(0) } else { s.min(size - 1) }
    };
    let e = if end.is_null() {
        if k > 0 { size } else { -1 }
    } else {
        let mut e = int32(h.ctx(), end)? as i64;
        if e < 0 {
            e += size;
        }
        if k > 0 { e.min(size) } else { e.max(-1) }
    };
    let mut out = Vec::new();
    let mut i = s;
    if k > 0 {
        while i < e {
            out.push(i as usize);
            i = match i.checked_add(k) {
                Some(n) => n,
                None => break,
            };
        }
    } else {
        while i > e {
            if i >= 0 && i < size {
                out.push(i as usize);
            }
            i = match i.checked_add(k) {
                Some(n) => n,
                None => break,
            };
        }
    }
    Ok(out)
}

/// `a[s:e:k]` on an array: new array, `C(1 + resultLength)`.
pub fn array_slice(
    h: &mut dyn Host,
    a: &Array,
    start: &Value,
    end: &Value,
    stride: &Value,
) -> Result<Value, RuntimeError> {
    let items = a.to_vec();
    let idx = slice_indices(h, items.len(), start, end, stride)?;
    h.ctx().charge(1 + idx.len() as i64)?;
    let out: Vec<Value> = idx.into_iter().map(|i| items[i].clone()).collect();
    let ram = h.ctx().ram.clone();
    Ok(Value::Array(Array::from_vec(&ram, out)?))
}

/// `s[a:b:k]` on a string: `C(1 + resultLength)`.
pub fn string_slice(
    h: &mut dyn Host,
    s: &LStr,
    start: &Value,
    end: &Value,
    stride: &Value,
) -> Result<Value, RuntimeError> {
    let idx = slice_indices(h, s.len(), start, end, stride)?;
    h.ctx().charge(1 + idx.len() as i64)?;
    let units: Vec<u16> = idx.into_iter().map(|i| s.units()[i]).collect();
    Ok(Value::Str(LStr::from_units(units)))
}

/// `i[s:e:k]` on an interval (semantics §7.4.6): elements are always reals.
pub fn interval_slice(
    h: &mut dyn Host,
    iv: &Rc<Interval>,
    start: &Value,
    end: &Value,
    stride: &Value,
) -> Result<Value, RuntimeError> {
    let ram = h.ctx().ram.clone();
    if iv.is_empty() {
        return Ok(Value::Array(Array::new(&ram)?));
    }
    if !iv.is_int() && !iv.is_bounded() {
        log_error(
            h,
            ErrorCode::CannotIterateUnboundedInterval,
            &[Value::Interval(iv.clone())],
        )?;
        return Ok(Value::Null);
    }
    // Spec §7.4.6 (Open): integer intervals do not check boundedness here.
    // The span is computed in the bounds' type (64-bit integers wrap).
    let (from, to, span) = match iv.bounds {
        Bounds::Int(f, t) => (f as f64, t as f64, t.wrapping_sub(f) as f64),
        Bounds::Real(f, t) => (f, t, t - f),
    };
    let mut step = if stride.is_null() {
        1.0
    } else {
        real(h.ctx(), stride)?
    };
    if step == 0.0 {
        step = 1.0;
    }
    // 64-bit positions: beyond 2^31 values a 32-bit size would saturate.
    let v5 = h.ctx().v(5);
    let count = if v5 {
        trunc(span / step.abs()).wrapping_add(1)
    } else {
        // Oracle (upstream c0918bf): up to v4 the size and positions are ints (a size beyond
        // 2^31 overflows to a negative one: an empty slice).
        i64::from(
            (trunc(span / step.abs()).clamp(i32::MIN as i64, i32::MAX as i64) as i32)
                .wrapping_add(1),
        )
    };
    let clamp_pos = |h: &mut dyn Host, v: &Value, dflt: i64| -> Result<i64, RuntimeError> {
        if v.is_null() {
            return Ok(dflt);
        }
        let mut p = longint(h.ctx(), v)?;
        if !v5 {
            p = i64::from(p as i32);
        }
        if p < 0 {
            p = p.wrapping_add(count);
        }
        Ok(p.clamp(0, count.max(0)))
    };
    let s = clamp_pos(h, start, 0)?;
    let e = clamp_pos(h, end, count)?;
    let mut out = Vec::new();
    let mut p = s;
    while p < e {
        let x = if step >= 0.0 {
            from + p as f64 * step
        } else {
            to + p as f64 * step
        };
        out.push(Value::Real(x));
        p += 1;
    }
    // Oracle: an interval slice charges `C(2 · resultSize)` (`[1..4][::]` costs 10).
    h.ctx().charge(2 * out.len() as i64)?;
    Ok(Value::Array(Array::from_vec(&ram, out)?))
}

/// Generic slice: arrays, strings, intervals; anything else logs `VALUE_IS_NOT_AN_ARRAY`.
pub fn slice(
    h: &mut dyn Host,
    c: &Value,
    start: &Value,
    end: &Value,
    stride: &Value,
) -> Result<Value, RuntimeError> {
    match c {
        Value::Array(a) => array_slice(h, a, start, end, stride),
        Value::Str(s) => string_slice(h, s, start, end, stride),
        Value::Interval(i) => interval_slice(h, i, start, end, stride),
        _ => {
            log_error(h, ErrorCode::ValueIsNotAnArray, std::slice::from_ref(c))?;
            Ok(Value::Null)
        }
    }
}

fn concurrent() -> RuntimeError {
    RuntimeError::new(ErrorCode::ModificationDuringIteration)
}

/// Fail-fast cursor over a map in insertion order (Java `LinkedHashMap` iterator semantics):
/// a structural modification is detected at the **next** step; one made during the last
/// step goes unnoticed.
pub struct MapCursor {
    map: Rc<Map>,
    pos: usize,
    has_next: bool,
    expected: u64,
}

impl MapCursor {
    /// Starts iterating.
    pub fn new(map: Rc<Map>) -> Self {
        let has_next = !map.is_empty();
        let expected = map.mod_count();
        MapCursor {
            map,
            pos: 0,
            has_next,
            expected,
        }
    }

    /// Next `(key, value)`, `Ok(None)` at the end, fatal `MODIFICATION_DURING_ITERATION` if the
    /// map was structurally modified since the previous step.
    pub fn next_entry(&mut self) -> Result<Option<(Value, Value)>, RuntimeError> {
        if !self.has_next {
            return Ok(None);
        }
        if self.map.mod_count() != self.expected {
            return Err(concurrent());
        }
        let e = self.map.entry_at(self.pos);
        self.pos += 1;
        self.has_next = self.pos < self.map.len();
        Ok(e)
    }
}

/// Fail-fast cursor over a set (same rules as [`MapCursor`]).
pub struct SetCursor {
    set: Rc<Set>,
    pos: usize,
    has_next: bool,
    expected: u64,
}

impl SetCursor {
    /// Starts iterating.
    pub fn new(set: Rc<Set>) -> Self {
        let has_next = !set.is_empty();
        let expected = set.mod_count();
        SetCursor {
            set,
            pos: 0,
            has_next,
            expected,
        }
    }

    /// Next element.
    pub fn next_value(&mut self) -> Result<Option<Value>, RuntimeError> {
        if !self.has_next {
            return Ok(None);
        }
        if self.set.mod_count() != self.expected {
            return Err(concurrent());
        }
        let e = self.set.get_index(self.pos);
        self.pos += 1;
        self.has_next = self.pos < self.set.len();
        Ok(e)
    }
}
