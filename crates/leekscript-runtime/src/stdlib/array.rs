//! Array functions for v4+ arrays (stdlib §5; charges operations §3.4).
//!
// Callback loops (`arrayMap`, `arrayFilter`, …) re-read the current size before each step and
// read the element at that step, as specified for `arrayMap` (stdlib §5.26) and for `foreach`
// (semantics §6.3); the specification does not detail the other loops, the same rule is used.

use std::cmp::Ordering;
use std::rc::Rc;

use crate::convert::{comparator_sign, real, truthy};
use crate::ctx::{Host, log_error};
use crate::error::{ErrorCode, RuntimeError};
use crate::lstr::LStr;
use crate::numfmt::bigint_to_f64;
use crate::operators::strict_eq;
use crate::random::leek_shuffle;
use crate::render::{MAX_STRING_LENGTH, string_too_long, to_lstr};
use crate::timsort::timsort;
use crate::value::{Array, Map, Set, Value, canonical_bits};

use super::{arg, array_param, empty_array, fn_param, int_param, sort_cost};

fn new_array(h: &mut dyn Host, items: Vec<Value>) -> Result<Value, RuntimeError> {
    let ram = h.ctx().ram.clone();
    Ok(Value::Array(Array::from_vec(&ram, items)?))
}

fn oob(h: &mut dyn Host, index: i64, size: usize) -> Result<(), RuntimeError> {
    log_error(
        h,
        ErrorCode::ArrayOutOfBound,
        // Oracle: rendered without charge (see `access::oob`).
        &[
            Value::from(index.to_string().as_str()),
            Value::from(size.to_string().as_str()),
        ],
    )
}

/// Java `Double.compare`.
pub fn double_compare(a: f64, b: f64) -> Ordering {
    if a < b {
        return Ordering::Less;
    }
    if a > b {
        return Ordering::Greater;
    }
    (canonical_bits(a) as i64).cmp(&(canonical_bits(b) as i64))
}

fn num_f64(v: &Value) -> f64 {
    match v {
        Value::Int(i) => *i as f64,
        Value::Real(r) => *r,
        Value::Big(b) => bigint_to_f64(&b.value),
        _ => 0.0,
    }
}

/// An integer against a real, exactly (as reals, integers beyond 2^53 would lose their units
/// and the order would not be transitive).
pub(crate) fn long_double_cmp(l: i64, d: f64) -> Ordering {
    let c = double_compare(l as f64, d);
    if c != Ordering::Equal {
        return c;
    }
    // `d` is then an integer equal to `l` rounded; 2^63 is above every i64.
    if d >= 9_223_372_036_854_775_808.0 {
        Ordering::Less
    } else {
        l.cmp(&(d as i64))
    }
}

/// `exact`: an integer against a real exactly (v5); otherwise as reals (v1–4; oracle,
/// upstream c0918bf).
fn numeric_cmp(a: &Value, b: &Value, exact: bool) -> Ordering {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Int(x), Value::Real(y)) if exact => long_double_cmp(*x, *y),
        (Value::Real(x), Value::Int(y)) if exact => long_double_cmp(*y, *x).reverse(),
        (Value::Big(x), Value::Big(y)) => x.value.cmp(&y.value),
        (Value::Big(x), Value::Int(y)) => x.value.cmp(&(*y).into()),
        (Value::Int(x), Value::Big(y)) => num_bigint::BigInt::from(*x).cmp(&y.value),
        _ => double_compare(num_f64(a), num_f64(b)),
    }
}

/// The default sort order (stdlib §1.9): type ids first, then within the type.
pub fn sort_order(a: &Value, b: &Value, exact: bool) -> Ordering {
    let (ta, tb) = (a.type_id(), b.type_id());
    if ta != tb {
        return ta.cmp(&tb);
    }
    match (a, b) {
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        (Value::Str(x), Value::Str(y)) => x.units().cmp(y.units()),
        (Value::Array(x), Value::Array(y)) => x.len().cmp(&y.len()),
        _ if a.is_number() => numeric_cmp(a, b, exact),
        _ => Ordering::Equal,
    }
}

/// The min/max order (stdlib §1.9), a non-symmetric relation.
pub fn minmax_cmp(a: &Value, b: &Value, exact: bool) -> i32 {
    let ord = |o: Ordering| match o {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    };
    match a {
        Value::Null => {
            if b.is_null() {
                0
            } else {
                -1
            }
        }
        Value::Bool(x) => match b {
            Value::Null => 1,
            Value::Bool(y) => ord(x.cmp(y)),
            _ => -1,
        },
        Value::Int(_) | Value::Real(_) | Value::Big(_) => match b {
            Value::Int(_) | Value::Real(_) | Value::Big(_) => ord(numeric_cmp(a, b, exact)),
            Value::Bool(_) | Value::Null => 1,
            _ => -1,
        },
        Value::Str(x) => match b {
            Value::Str(y) => ord(x.units().cmp(y.units())),
            Value::Int(_) | Value::Real(_) | Value::Big(_) | Value::Bool(_) | Value::Null => 1,
            _ => -1,
        },
        _ => -1,
    }
}

/// Minimum (`want = -1`) or maximum (`want = 1`) under the min/max order.
pub fn pick_minmax(values: &[Value], want: i32, exact: bool) -> Value {
    let mut it = values.iter();
    let Some(first) = it.next() else {
        return Value::Null;
    };
    let mut cur = first.clone();
    for v in it {
        let c = minmax_cmp(v, &cur, exact);
        if (want < 0 && c < 0) || (want > 0 && c > 0) {
            cur = v.clone();
        }
    }
    cur
}

/// Sorts a vector with Java's TimSort and a fallible comparator.
pub fn sort_values<F>(items: &mut Vec<Value>, mut cmp: F) -> Result<(), RuntimeError>
where
    F: FnMut(&Value, &Value) -> Result<i32, RuntimeError>,
{
    let mut perm: Vec<usize> = (0..items.len()).collect();
    let snapshot = items.clone();
    let r = timsort(&mut perm, |i, j| cmp(&snapshot[i], &snapshot[j]));
    *items = perm.into_iter().map(|i| snapshot[i].clone()).collect();
    r
}

fn ord_i32(o: Ordering) -> i32 {
    match o {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// `count(a)`.
pub fn count(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(
        array_param(h, args, 0)?.map_or(0, |a| a.len() as i64),
    ))
}

/// `isEmpty(a)`.
pub fn is_empty(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Bool(
        array_param(h, args, 0)?.is_some_and(|a| a.is_empty()),
    ))
}

/// `push(a, v)`.
pub fn push(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    if let Some(a) = array_param(h, args, 0)? {
        a.push(arg(args, 1))?;
    }
    Ok(Value::Null)
}

/// `pushAll(a, b)`: RAM first, then `C(1 + n_b)`.
pub fn push_all(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    let Some(b) = array_param(h, args, 1)? else {
        return Ok(Value::Null);
    };
    let items = b.to_vec();
    let n = items.len() as i64;
    a.extend(items)?;
    h.ctx().charge(1 + n)?;
    Ok(Value::Null)
}

/// `unshift(a, v)`: RAM first, then `C(1 + n)`.
pub fn unshift(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    let n = a.len() as i64;
    a.insert(0, arg(args, 1))?;
    h.ctx().charge(1 + n)?;
    Ok(Value::Null)
}

/// `insert(a, v, position)`: operations first, then RAM.
pub fn insert(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    let Some(mut pos) = int_param(h, args, 2)? else {
        return Ok(Value::Null);
    };
    let n = a.len() as i64;
    if pos < 0 {
        pos = pos.wrapping_add(n);
    }
    h.ctx().charge(1 + n.wrapping_sub(pos).max(0))?;
    if pos < 0 || pos > n {
        oob(h, pos, n as usize)?;
        return Ok(Value::Null);
    }
    a.insert(pos as usize, arg(args, 1))?;
    Ok(Value::Null)
}

/// `pop(a)`: empty → logs `ARRAY_OUT_OF_BOUND(0, 0)`, null.
pub fn pop(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    match a.pop() {
        Some(v) => Ok(v),
        None => {
            oob(h, 0, 0)?;
            Ok(Value::Null)
        }
    }
}

/// `shift(a)`: `C(1 + n)`; empty → logs `ARRAY_OUT_OF_BOUND(0, 0)`, null.
pub fn shift(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + a.len() as i64)?;
    match a.remove(0) {
        Some(v) => Ok(v),
        None => {
            oob(h, 0, 0)?;
            Ok(Value::Null)
        }
    }
}

/// `remove(a, index)`: no negative normalisation; index truncated to 32 bits.
pub fn remove(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    let Some(i) = int_param(h, args, 1)? else {
        return Ok(Value::Null);
    };
    let i = i as i32 as i64;
    let n = a.len() as i64;
    h.ctx().charge(1 + (n - i - 1).max(0))?;
    if i < 0 || i >= n {
        oob(h, i, n as usize)?;
        return Ok(Value::Null);
    }
    Ok(a.remove(i as usize).unwrap_or_default())
}

/// `removeElement(a, v)`: first natively-equal element.
pub fn remove_element(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + a.len() as i64)?;
    let v = arg(args, 1);
    let pos = a.borrow().iter().position(|e| e.native_eq(&v));
    if let Some(p) = pos {
        a.remove(p);
    }
    Ok(Value::Null)
}

/// `arrayRemoveAll(a, v)`.
pub fn remove_all(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + a.len() as i64)?;
    let v = arg(args, 1);
    // v5: the same equality as `search(a, v)` (`1 == 1.0`); before, Java `equals`.
    let loose = h.ctx().v(5);
    let mut kept: Vec<Value> = Vec::new();
    for e in a.to_vec() {
        let found = if loose {
            strict_eq(h.ctx(), &v, &e)?
        } else {
            crate::operators::value_equals(h.ctx(), &v, &e)
        };
        if !found {
            kept.push(e);
        }
    }
    a.replace_all(kept)?;
    Ok(Value::Null)
}

/// `arrayClear(a)`: returns `a` itself.
pub fn clear(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return empty_array(h);
    };
    a.clear();
    Ok(Value::Array(a))
}

/// `fill(a, v[, size])`: `C(max(0, size))`, no `+1`.
pub fn fill(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    let v = arg(args, 1);
    let n = a.len() as i64;
    let size = if args.len() > 2 {
        match int_param(h, args, 2)? {
            Some(s) => s,
            None => return Ok(Value::Null),
        }
    } else {
        n
    };
    if size > i32::MAX as i64 {
        return Err(RuntimeError::out_of_memory(None));
    }
    h.ctx().charge(size.max(0))?;
    if size >= n {
        // Check the RAM growth before materialising a possibly huge vector.
        let diff = size - n;
        let ram = a.ram().clone();
        let check = ram.alloc(diff);
        ram.free(diff);
        check?;
        a.replace_all(vec![v; size as usize])?;
    } else {
        a.modify(|items| {
            for slot in items.iter_mut().take(size.max(0) as usize) {
                *slot = v.clone();
            }
        })?;
    }
    Ok(Value::Null)
}

/// `reverse(a)`: `C(1 + n)`.
pub fn reverse(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + a.len() as i64)?;
    a.modify(|items| items.reverse())?;
    Ok(Value::Null)
}

fn shuffle_array(h: &mut dyn Host, a: &Rc<Array>) -> Result<(), RuntimeError> {
    let mut items = a.to_vec();
    leek_shuffle(&mut h.ctx().rng, &mut items);
    a.replace_all(items)
}

/// `sort(a[, order])`: 1 descending, 2 shuffle, anything else ascending.
pub fn sort(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    let order = if args.len() > 1 {
        match int_param(h, args, 1)? {
            Some(o) => o,
            None => return Ok(Value::Null),
        }
    } else {
        0
    };
    h.ctx().charge(sort_cost(a.len()))?;
    if order == 2 {
        shuffle_array(h, &a)?;
        return Ok(Value::Null);
    }
    let mut items = a.to_vec();
    let exact = h.ctx().v(5);
    if order == 1 {
        sort_values(&mut items, |x, y| Ok(ord_i32(sort_order(y, x, exact))))?;
    } else {
        sort_values(&mut items, |x, y| Ok(ord_i32(sort_order(x, y, exact))))?;
    }
    a.replace_all(items)?;
    Ok(Value::Null)
}

/// `shuffle(a)`: one draw from the AI generator even for an empty array.
pub fn shuffle(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(sort_cost(a.len()))?;
    shuffle_array(h, &a)?;
    Ok(Value::Null)
}

/// `arraySort(a[, comparator])`: a sorted copy.
pub fn array_sort(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return empty_array(h);
    };
    let f = if args.len() > 1 {
        match fn_param(h, args, 1)? {
            Some(f) => Some(f),
            None => return empty_array(h),
        }
    } else {
        None
    };
    let mut items = a.to_vec();
    h.ctx().charge(sort_cost(items.len()))?;
    let exact = h.ctx().v(5);
    match f {
        None => sort_values(&mut items, |x, y| Ok(ord_i32(sort_order(x, y, exact))))?,
        Some(f) => sort_values(&mut items, |x, y| {
            let r = h.call(&f, &[x.clone(), y.clone()])?;
            comparator_sign(h.ctx(), &r)
        })?,
    }
    new_array(h, items)
}

/// `search(a, v[, start])`: strict equality (2 args) or native equality from `start`.
pub fn search(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Int(0));
    };
    let v = arg(args, 1);
    let items = a.to_vec();
    h.ctx().charge_unchecked(1);
    if args.len() > 2 {
        let Some(start) = int_param(h, args, 2)? else {
            return Ok(Value::Int(0));
        };
        // v5: clamped before any narrowing (a start of 2^32 is past the end); up to v4 converted
        // to int first (oracle, upstream c0918bf).
        let start = if h.ctx().v(5) {
            start
        } else {
            i64::from(start as i32)
        };
        let start = start.clamp(0, items.len() as i64) as usize;
        // v5: the same equality as `search(a, v)` (`1 == 1.0`); before, Java `equals`.
        let loose = h.ctx().v(5);
        for (i, e) in items.iter().enumerate().skip(start) {
            let found = if loose {
                strict_eq(h.ctx(), &v, e)?
            } else {
                crate::operators::value_equals(h.ctx(), &v, e)
            };
            if found {
                h.ctx().charge(i as i64)?;
                return Ok(Value::Int(i as i64));
            }
        }
        h.ctx().charge(items.len() as i64)?;
        return Ok(Value::Int(-1));
    }
    for (i, e) in items.iter().enumerate() {
        if strict_eq(h.ctx(), &v, e)? {
            h.ctx().charge(i as i64)?;
            return Ok(Value::Int(i as i64));
        }
    }
    h.ctx().charge(items.len() as i64)?;
    Ok(Value::Int(-1))
}

/// `inArray(a, v)`: strict equality.
pub fn in_array(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Bool(false));
    };
    let v = arg(args, 1);
    let items = a.to_vec();
    h.ctx().charge_unchecked(1);
    for (i, e) in items.iter().enumerate() {
        if strict_eq(h.ctx(), &v, e)? {
            h.ctx().charge(i as i64)?;
            return Ok(Value::Bool(true));
        }
    }
    h.ctx().charge(items.len() as i64)?;
    Ok(Value::Bool(false))
}

/// `join(a, glue)`: `C(1 + 2n)` + conversions; result over 2^25 units is `OUT_OF_MEMORY`.
pub fn join(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::from(""));
    };
    let glue = to_lstr(h, &arg(args, 1))?;
    let items = a.to_vec();
    h.ctx().charge(1 + 2 * items.len() as i64)?;
    let mut out: Vec<u16> = Vec::new();
    for (i, e) in items.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(glue.units());
        }
        let s = to_lstr(h, e)?;
        out.extend_from_slice(s.units());
        if out.len() > MAX_STRING_LENGTH {
            return Err(string_too_long(out.len()));
        }
    }
    crate::render::string_ops(h.ctx(), out.len())?;
    Ok(Value::Str(LStr::from_units(out)))
}

/// Sum of `real(v)` over values, left to right.
pub fn real_sum(h: &mut dyn Host, values: &[Value]) -> Result<f64, RuntimeError> {
    let mut s = 0.0;
    for v in values {
        s += real(h.ctx(), v)?;
    }
    Ok(s)
}

/// `sum(a)`: `C(1 + 2n)`.
pub fn sum(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Real(0.0));
    };
    let items = a.to_vec();
    h.ctx().charge(1 + 2 * items.len() as i64)?;
    Ok(Value::Real(real_sum(h, &items)?))
}

/// `average(a)`: `0.0` whenever the sum is 0.
pub fn average(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Real(0.0));
    };
    let items = a.to_vec();
    h.ctx().charge(1 + 2 * items.len() as i64)?;
    let s = real_sum(h, &items)?;
    Ok(Value::Real(if s == 0.0 {
        0.0
    } else {
        s / items.len() as f64
    }))
}

/// `arrayMin(a)`.
pub fn array_min(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    let items = a.to_vec();
    h.ctx().charge(1 + 2 * items.len() as i64)?;
    Ok(pick_minmax(&items, -1, h.ctx().v(5)))
}

/// `arrayMax(a)`.
pub fn array_max(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    let items = a.to_vec();
    h.ctx().charge(1 + 2 * items.len() as i64)?;
    Ok(pick_minmax(&items, 1, h.ctx().v(5)))
}

/// `arraySlice(a, start[, end[, stride]])`: `C(1 + resultSize)`.
pub fn slice(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return empty_array(h);
    };
    let stride = if args.len() > 3 {
        match int_param(h, args, 3)? {
            Some(k) => Value::Int(k),
            None => return empty_array(h),
        }
    } else {
        Value::Null
    };
    crate::access::array_slice(h, &a, &arg(args, 1), &arg(args, 2), &stride)
}

/// `arrayGet(a, index[, default])`: no error out of range.
pub fn get(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    let Some(mut i) = int_param(h, args, 1)? else {
        return Ok(Value::Null);
    };
    let n = a.len() as i64;
    if i < 0 {
        i = i.wrapping_add(n);
    }
    if i < 0 || i >= n {
        return Ok(arg(args, 2));
    }
    Ok(a.get(i as usize).unwrap_or_default())
}

/// `arrayConcat(a, b)`: as `a + b`.
pub fn concat(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return empty_array(h);
    };
    let Some(b) = array_param(h, args, 1)? else {
        return empty_array(h);
    };
    crate::operators::add(h, &Value::Array(a), &Value::Array(b))
}

fn call3(
    h: &mut dyn Host,
    f: &Value,
    v: Value,
    i: usize,
    a: &Rc<Array>,
) -> Result<Value, RuntimeError> {
    h.call(f, &[v, Value::Int(i as i64), Value::Array(a.clone())])
}

fn array_and_fn(
    h: &mut dyn Host,
    args: &[Value],
) -> Result<Option<(Rc<Array>, Value)>, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(None);
    };
    let Some(f) = fn_param(h, args, 1)? else {
        return Ok(None);
    };
    Ok(Some((a, f)))
}

/// `arrayMap(a, f)`: `C(1 + 2n)`.
pub fn map(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some((a, f)) = array_and_fn(h, args)? else {
        return empty_array(h);
    };
    h.ctx().charge(1 + 2 * a.len() as i64)?;
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(v) = a.get(i) {
        out.push(call3(h, &f, v, i, &a)?);
        i += 1;
    }
    new_array(h, out)
}

/// `arrayFilter(a, f)`: `C(1 + 2n)`.
pub fn filter(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some((a, f)) = array_and_fn(h, args)? else {
        return empty_array(h);
    };
    h.ctx().charge(1 + 2 * a.len() as i64)?;
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(v) = a.get(i) {
        if truthy(&call3(h, &f, v.clone(), i, &a)?) {
            out.push(v);
        }
        i += 1;
    }
    new_array(h, out)
}

/// `arrayFind(a, f)`: `U(1)`, then `C(i)` at the match or `C(n)`.
pub fn find(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some((a, f)) = array_and_fn(h, args)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge_unchecked(1);
    let mut i = 0;
    while let Some(v) = a.get(i) {
        if truthy(&call3(h, &f, v.clone(), i, &a)?) {
            h.ctx().charge(i as i64)?;
            return Ok(v);
        }
        i += 1;
    }
    h.ctx().charge(a.len() as i64)?;
    Ok(Value::Null)
}

fn some_every(h: &mut dyn Host, args: &[Value], every: bool) -> Result<Value, RuntimeError> {
    let Some((a, f)) = array_and_fn(h, args)? else {
        return Ok(Value::Bool(false));
    };
    h.ctx().charge_unchecked(1);
    let mut i = 0;
    while let Some(v) = a.get(i) {
        let t = truthy(&call3(h, &f, v, i, &a)?);
        if t != every {
            h.ctx().charge(i as i64)?;
            return Ok(Value::Bool(!every));
        }
        i += 1;
    }
    h.ctx().charge(a.len() as i64)?;
    Ok(Value::Bool(every))
}

/// `arraySome(a, f)`.
pub fn some(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    some_every(h, args, false)
}

/// `arrayEvery(a, f)`.
pub fn every(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    some_every(h, args, true)
}

/// `arrayIter(a, f)`: `C(1 + n)`.
pub fn iter(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some((a, f)) = array_and_fn(h, args)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + a.len() as i64)?;
    let mut i = 0;
    while let Some(v) = a.get(i) {
        call3(h, &f, v, i, &a)?;
        i += 1;
    }
    Ok(Value::Null)
}

/// `arrayFoldLeft(a, f, init)`: `acc = f(acc, v, i, a)`.
pub fn fold_left(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some((a, f)) = array_and_fn(h, args)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + 2 * a.len() as i64)?;
    let mut acc = arg(args, 2);
    let mut i = 0;
    while let Some(v) = a.get(i) {
        acc = h.call(&f, &[acc, v, Value::Int(i as i64), Value::Array(a.clone())])?;
        i += 1;
    }
    Ok(acc)
}

/// `arrayFoldRight(a, f, init)`: `acc = f(v, acc, i, a)` from the end.
pub fn fold_right(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some((a, f)) = array_and_fn(h, args)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + 2 * a.len() as i64)?;
    let mut acc = arg(args, 2);
    let mut i = a.len();
    while i > 0 {
        i -= 1;
        let Some(v) = a.get(i) else {
            break;
        };
        acc = h.call(&f, &[v, acc, Value::Int(i as i64), Value::Array(a.clone())])?;
    }
    Ok(acc)
}

/// `arrayPartition(a, f)`: `[accepted, rejected]`.
pub fn partition(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some((a, f)) = array_and_fn(h, args)? else {
        return empty_array(h);
    };
    h.ctx().charge(1 + 2 * a.len() as i64)?;
    let (mut yes, mut no) = (Vec::new(), Vec::new());
    let mut i = 0;
    while let Some(v) = a.get(i) {
        if truthy(&call3(h, &f, v.clone(), i, &a)?) {
            yes.push(v);
        } else {
            no.push(v);
        }
        i += 1;
    }
    let y = new_array(h, yes)?;
    let n = new_array(h, no)?;
    new_array(h, vec![y, n])
}

fn flatten_into(
    h: &mut dyn Host,
    a: &Array,
    depth: i64,
    out: &mut Vec<Value>,
    guard: usize,
) -> Result<(), RuntimeError> {
    if guard > crate::operators::MAX_NATIVE_DEPTH {
        return Err(RuntimeError::new(ErrorCode::Stackoverflow));
    }
    let items = a.to_vec();
    h.ctx().charge(1 + 2 * items.len() as i64)?;
    for e in items {
        match &e {
            Value::Array(inner) if depth > 0 => flatten_into(h, inner, depth - 1, out, guard + 1)?,
            _ => out.push(e),
        }
    }
    Ok(())
}

/// `arrayFlatten(a[, depth])`: depth defaults to 1.
pub fn flatten(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return empty_array(h);
    };
    let depth = if args.len() > 1 {
        match int_param(h, args, 1)? {
            Some(d) => d,
            None => return empty_array(h),
        }
    } else {
        1
    };
    let mut out = Vec::new();
    flatten_into(h, &a, depth, &mut out, 0)?;
    new_array(h, out)
}

/// `arrayRandom(a[, count])`: `C(5 + n)`, then a shuffle of a copy (`C(sort cost)`, one draw).
pub fn random(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return empty_array(h);
    };
    let count = if args.len() > 1 {
        match int_param(h, args, 1)? {
            Some(c) => (c as i32).max(0) as usize,
            None => return empty_array(h),
        }
    } else {
        1
    };
    let mut items = a.to_vec();
    h.ctx().charge(5 + items.len() as i64)?;
    h.ctx().charge(sort_cost(items.len()))?;
    leek_shuffle(&mut h.ctx().rng, &mut items);
    items.truncate(count);
    new_array(h, items)
}

/// `arrayFrequencies(a)`: `C(3n)`.
pub fn frequencies(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let ram = h.ctx().ram.clone();
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Map(Map::new(&ram)?));
    };
    let items = a.to_vec();
    h.ctx().charge(3 * items.len() as i64)?;
    let m = Map::new(&ram)?;
    for e in items {
        let c = match m.get(&e) {
            Some(Value::Int(c)) => c + 1,
            _ => 1,
        };
        // Java `merge`: one billed lookup per element.
        m.insert_unbilled(e, Value::Int(c))?;
    }
    Ok(Value::Map(m))
}

/// `arrayChunk(a, size)`: `C(3n)`.
pub fn chunk(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return empty_array(h);
    };
    let Some(size) = int_param(h, args, 1)? else {
        return empty_array(h);
    };
    let items = a.to_vec();
    let n = items.len();
    h.ctx().charge(3 * n as i64)?;
    let len = size.min(n as i64).max(1) as usize;
    let chunks = (n as f32 / len as f32).ceil() as usize;
    let mut out = Vec::with_capacity(chunks);
    for c in 0..chunks {
        let start = c * len;
        if start >= n {
            break;
        }
        let end = (start + len).min(n);
        out.push(new_array(h, items[start..end].to_vec())?);
    }
    new_array(h, out)
}

/// `arrayUnique(a)`: `C(3n)`.
pub fn unique(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return empty_array(h);
    };
    let items = a.to_vec();
    h.ctx().charge(3 * items.len() as i64)?;
    let ram = h.ctx().ram.clone();
    let seen = Set::new(&ram)?;
    let mut out = Vec::new();
    // A plain Java set in the reference: no lookup billed.
    for e in items {
        if seen.insert_unbilled(e.clone())? {
            out.push(e);
        }
    }
    new_array(h, out)
}

/// `arrayRotate(a, n)`: right rotation, `C(1 + n)`.
pub fn rotate(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = array_param(h, args, 0)? else {
        return empty_array(h);
    };
    let Some(k) = int_param(h, args, 1)? else {
        return empty_array(h);
    };
    let items = a.to_vec();
    let n = items.len();
    h.ctx().charge(1 + n as i64)?;
    if n == 0 {
        return empty_array(h);
    }
    let shift = k.rem_euclid(n as i64) as usize;
    let mut out = vec![Value::Null; n];
    for (i, v) in items.into_iter().enumerate() {
        out[(i + shift) % n] = v;
    }
    new_array(h, out)
}

/// `arrayToSet(a)`: `C(1 + 2n)`.
pub fn to_set(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let ram = h.ctx().ram.clone();
    let Some(a) = array_param(h, args, 0)? else {
        return Ok(Value::Set(Set::new(&ram)?));
    };
    let items = a.to_vec();
    h.ctx().charge(1 + 2 * items.len() as i64)?;
    Ok(Value::Set(Set::from_values(&ram, items)?))
}
