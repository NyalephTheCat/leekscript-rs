//! Library functions on legacy arrays (v1–3; legacy spec §8, charges operations §3.7).
//!
//! These implementations replace the v4 ones when the running version is below 4 (see
//! [`super::FnDef::legacy`]). Positions are 0-based indexes in the sequence, not keys.
//! Array arguments that are not legacy arrays log `WRONG_ARGUMENT_TYPE` and an empty legacy
//! array is substituted (legacy spec §5.10).

use std::cmp::Ordering;
use std::rc::Rc;

use crate::convert::{int32, longint, real, truthy};
use crate::ctx::{Ctx, Host};
use crate::error::RuntimeError;
use crate::legacy::{self, LegacyArray, create_charge};
use crate::lstr::LStr;
use crate::operators::{clone_value, loose_eq};
use crate::random::leek_shuffle;
use crate::render::{MAX_STRING_LENGTH, string_too_long, to_lstr};
use crate::value::Value;

use super::array::pick_minmax;
use super::{arg, sort_cost, wrong_argument};

fn v1(h: &mut dyn Host) -> bool {
    h.ctx().version.0 == 1
}

/// A legacy-array argument; anything else logs `WRONG_ARGUMENT_TYPE` and an empty array is
/// substituted.
pub fn larr(h: &mut dyn Host, args: &[Value], i: usize) -> Result<Rc<LegacyArray>, RuntimeError> {
    match arg(args, i) {
        Value::Legacy(a) => Ok(a),
        other => {
            wrong_argument(h, i + 1, &other, "Array (V1-3)")?;
            let ram = h.ctx().ram.clone();
            LegacyArray::new(&ram)
        }
    }
}

/// The v1 copy of a stored value (`push`, `fill`, `unshift`…); other versions share.
fn store_copy(h: &mut dyn Host, v: &Value) -> Result<Value, RuntimeError> {
    if v1(h) {
        legacy::v1_copy(h.ctx(), v)
    } else {
        Ok(v.clone())
    }
}

/// Renumbers the integer keys of `entries` 0, 1, 2… and installs them (re-indexing `U(size)`).
fn install_reindexed(
    ctx: &mut Ctx,
    a: &LegacyArray,
    entries: Vec<(Value, Value)>,
) -> Result<(), RuntimeError> {
    let mut n = 0i64;
    let entries: Vec<(Value, Value)> = entries
        .into_iter()
        .map(|(k, v)| match k {
            Value::Int(_) => {
                let k = Value::Int(n);
                n += 1;
                (k, v)
            }
            other => (other, v),
        })
        .collect();
    ctx.charge_unchecked(entries.len() as i64);
    a.replace_entries(entries, true)
}

fn ord_i32(o: Ordering) -> i32 {
    match o {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

fn num_f64(v: &Value) -> f64 {
    match v {
        Value::Int(i) => *i as f64,
        Value::Real(r) => *r,
        Value::Big(b) => crate::numfmt::bigint_to_f64(&b.value),
        _ => 0.0,
    }
}

fn double_cmp(a: f64, b: f64) -> Ordering {
    super::array::double_compare(a, b)
}

/// Type rank of the legacy value order: v1 (`LeekValueManager` ranks: number < boolean <
/// array < null < string < function < class < object < set < interval), v2–3 the v4 type
/// order (type ids).
fn rank(v: &Value, v1: bool) -> i64 {
    if !v1 {
        return v.type_id();
    }
    match v {
        Value::Int(_) | Value::Real(_) | Value::Big(_) => 1,
        Value::Bool(_) => 2,
        Value::Array(_) | Value::Legacy(_) | Value::Map(_) => 3,
        Value::Null => 4,
        Value::Str(_) => 5,
        Value::Function(_) => 6,
        Value::Class(_) => 7,
        Value::Object(_) | Value::Instance(_) => 8,
        Value::Set(_) => 9,
        Value::Interval(_) => 10,
    }
}

fn container_len(v: &Value) -> usize {
    match v {
        Value::Legacy(a) => a.len(),
        Value::Array(a) => a.len(),
        Value::Map(m) => m.len(),
        _ => 0,
    }
}

/// The legacy value order (legacy spec §8.3).
pub fn value_order(a: &Value, b: &Value, v1: bool) -> Ordering {
    let (ra, rb) = (rank(a, v1), rank(b, v1));
    if ra != rb {
        return ra.cmp(&rb);
    }
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        (Value::Str(x), Value::Str(y)) => x.units().cmp(y.units()),
        // An integer against a real exactly (Java `compareNumbers`).
        (Value::Int(x), Value::Real(y)) => super::array::long_double_cmp(*x, *y),
        (Value::Real(x), Value::Int(y)) => super::array::long_double_cmp(*y, *x).reverse(),
        _ if a.is_number() && b.is_number() => double_cmp(num_f64(a), num_f64(b)),
        _ if a.type_id() == crate::value::TYPE_ARRAY => container_len(a).cmp(&container_len(b)),
        _ => Ordering::Equal,
    }
}

/// The key order: integers numerically, before strings; strings by `compareTo`.
fn key_order(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Str(x), Value::Str(y)) => x.units().cmp(y.units()),
        (Value::Int(_), _) => Ordering::Less,
        (_, Value::Int(_)) => Ordering::Greater,
        _ => Ordering::Equal,
    }
}

/// Sorts entries with Java's stable TimSort.
fn sort_entries<F>(entries: &mut Vec<(Value, Value)>, mut cmp: F) -> Result<(), RuntimeError>
where
    F: FnMut(&(Value, Value), &(Value, Value)) -> Result<i32, RuntimeError>,
{
    let mut perm: Vec<usize> = (0..entries.len()).collect();
    let snapshot = entries.clone();
    let r = crate::timsort::timsort(&mut perm, |i, j| cmp(&snapshot[i], &snapshot[j]));
    *entries = perm.into_iter().map(|i| snapshot[i].clone()).collect();
    r
}

/// The declared parameter count of a callback (legacy callbacks dispatch on it).
fn arity(h: &mut dyn Host, f: &Value) -> usize {
    h.param_count(f).unwrap_or(1)
}

// ---------------------------------------------------------------------------------------------
// Size and element functions

/// `count(a)`.
pub fn count(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(larr(h, args, 0)?.len() as i64))
}

/// `isEmpty(a)`.
pub fn is_empty(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Bool(larr(h, args, 0)?.is_empty()))
}

/// `push(a, v)`: append with the next index (v1 copies `v`).
pub fn push(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let v = store_copy(h, &arg(args, 1))?;
    legacy::push(h.ctx(), &a, v)?;
    Ok(Value::Null)
}

/// `pushAll(a, b)`: push every value of `b` (`C(1 + |b|)`).
pub fn push_all(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let b = larr(h, args, 1)?;
    let values = b.values();
    h.ctx().charge(1 + values.len() as i64)?;
    for v in values {
        let v = store_copy(h, &v)?;
        legacy::push(h.ctx(), &a, v)?;
    }
    Ok(Value::Null)
}

/// Inserts `v` before position `p` (`0 ≤ p < len` or `p == 0`) and re-indexes.
fn insert_before(
    h: &mut dyn Host,
    a: &LegacyArray,
    v: Value,
    p: usize,
) -> Result<(), RuntimeError> {
    let mut entries = a.entries();
    entries.insert(p.min(entries.len()), (Value::Int(0), v));
    install_reindexed(h.ctx(), a, entries)?;
    create_charge(h.ctx(), a.len())
}

/// `unshift(a, v)`: insert at the front, re-index (`C(1 + n)`; v1 copies `v`).
pub fn unshift(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let v = store_copy(h, &arg(args, 1))?;
    h.ctx().charge(1 + a.len() as i64)?;
    insert_before(h, &a, v, 0)?;
    Ok(Value::Null)
}

/// `insert(a, v, p)`: `p < 0` nothing; `p ≥ count` push; otherwise insert before the p-th
/// element and re-index.
pub fn insert(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let v = arg(args, 1);
    let p = longint(h.ctx(), &arg(args, 2))?;
    let n = a.len() as i64;
    h.ctx().charge(1 + (n - p).max(0))?;
    if p < 0 {
        return Ok(Value::Null);
    }
    if p >= n {
        let v = store_copy(h, &v)?;
        legacy::push(h.ctx(), &a, v)?;
        return Ok(Value::Null);
    }
    insert_before(h, &a, v, p as usize)?;
    Ok(Value::Null)
}

/// Removes the element at position `p`, re-indexes, returns its value.
fn remove_position(h: &mut dyn Host, a: &LegacyArray, p: usize) -> Result<Value, RuntimeError> {
    let mut entries = a.entries();
    if p >= entries.len() {
        return Ok(Value::Null);
    }
    let (_, v) = entries.remove(p);
    install_reindexed(h.ctx(), a, entries)?;
    Ok(v)
}

/// `remove(a, p)`: `C(1 + max(0, n − p − 1))`; out of range → null.
pub fn remove(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let p = longint(h.ctx(), &arg(args, 1))?;
    let n = a.len() as i64;
    h.ctx().charge(1 + (n - p - 1).max(0))?;
    if p < 0 || p >= n {
        return Ok(Value::Null);
    }
    remove_position(h, &a, p as usize)
}

/// `pop(a)`: removes the last element by position, re-indexes, returns it.
pub fn pop(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    h.ctx().charge(1)?;
    if a.is_empty() {
        return Ok(Value::Null);
    }
    let n = a.len();
    remove_position(h, &a, n - 1)
}

/// `shift(a)`: removes the first element, re-indexes, returns it (`C(1 + n)`).
pub fn shift(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    h.ctx().charge(1 + a.len() as i64)?;
    if a.is_empty() {
        return Ok(Value::Null);
    }
    remove_position(h, &a, 0)
}

/// `removeKey(a, k)`: removes by key, no re-index (`C(1 + n)`).
pub fn remove_key(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    h.ctx().charge(1 + a.len() as i64)?;
    let k = legacy::key(h.ctx(), &arg(args, 1))?;
    legacy::lookup_charge(h.ctx(), &a, &k);
    a.remove_key(&k);
    Ok(Value::Null)
}

/// `removeElement(a, v)`: removes the first element of the same type loosely equal to `v`,
/// no re-index (`C(1 + n)`).
pub fn remove_element(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let v = arg(args, 1);
    h.ctx().charge(1 + a.len() as i64)?;
    for (k, e) in a.entries() {
        if e.type_id() == v.type_id() && loose_eq(h.ctx(), &e, &v)? {
            a.remove_key(&k);
            break;
        }
    }
    Ok(Value::Null)
}

/// `fill(a, v[, n])`: `a[i] = v` for i in 0..n (default: count), `C(3)` per index.
pub fn fill(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let v = arg(args, 1);
    let n = if args.len() > 2 {
        longint(h.ctx(), &arg(args, 2))?
    } else {
        a.len() as i64
    };
    for i in 0..n.max(0) {
        let v = store_copy(h, &v)?;
        legacy::set(h.ctx(), &a, &Value::Int(i), v)?;
        h.ctx().charge(3)?;
    }
    Ok(Value::Null)
}

/// `reverse(a)`: reverses the sequence then re-indexes (`C(1 + n)`).
pub fn reverse(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    h.ctx().charge(1 + a.len() as i64)?;
    let mut entries = a.entries();
    entries.reverse();
    install_reindexed(h.ctx(), &a, entries)?;
    Ok(Value::Null)
}

/// `assocReverse(a)`: reverses the sequence keeping the keys (`C(1 + n)`).
pub fn assoc_reverse(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    h.ctx().charge(1 + a.len() as i64)?;
    let mut entries = a.entries();
    entries.reverse();
    a.replace_entries(entries, false)?;
    Ok(Value::Null)
}

// ---------------------------------------------------------------------------------------------
// Sorting

fn sort_by_value(
    h: &mut dyn Host,
    a: &LegacyArray,
    desc: bool,
    keep_keys: bool,
) -> Result<(), RuntimeError> {
    let v1 = v1(h);
    let mut entries = a.entries();
    sort_entries(&mut entries, |x, y| {
        let o = ord_i32(value_order(&x.1, &y.1, v1));
        Ok(if desc { -o } else { o })
    })?;
    if keep_keys {
        a.replace_entries(entries, false)
    } else {
        install_reindexed(h.ctx(), a, entries)
    }
}

fn sort_by_key(a: &LegacyArray, desc: bool) -> Result<(), RuntimeError> {
    let mut entries = a.entries();
    sort_entries(&mut entries, |x, y| {
        let o = ord_i32(key_order(&x.0, &y.0));
        Ok(if desc { -o } else { o })
    })?;
    a.replace_entries(entries, false)
}

/// `sort(a[, order])` (legacy spec §8.3).
pub fn sort(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let order = if args.len() > 1 {
        longint(h.ctx(), &arg(args, 1))?
    } else {
        0
    };
    h.ctx().charge(sort_cost(a.len()))?;
    match order {
        0 => sort_by_value(h, &a, false, false)?,
        1 => sort_by_value(h, &a, true, false)?,
        2 => {
            let mut entries = a.entries();
            leek_shuffle(&mut h.ctx().rng, &mut entries);
            install_reindexed(h.ctx(), &a, entries)?;
        }
        3 => sort_by_value(h, &a, false, true)?,
        5 => sort_by_key(&a, false)?,
        6 => sort_by_key(&a, true)?,
        _ => sort_by_value(h, &a, true, true)?,
    }
    Ok(Value::Null)
}

/// `shuffle(a)`: `sort(a, 2)`.
pub fn shuffle(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    h.ctx().charge(sort_cost(a.len()))?;
    let mut entries = a.entries();
    leek_shuffle(&mut h.ctx().rng, &mut entries);
    install_reindexed(h.ctx(), &a, entries)?;
    Ok(Value::Null)
}

/// `assocSort(a[, o])`: by value keeping keys; o = 0 ascending, else descending.
pub fn assoc_sort(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let o = if args.len() > 1 {
        longint(h.ctx(), &arg(args, 1))?
    } else {
        0
    };
    h.ctx().charge(sort_cost(a.len()))?;
    sort_by_value(h, &a, o != 0, true)?;
    Ok(Value::Null)
}

/// `keySort(a[, o])`: by key; o = 1 descending, else ascending.
pub fn key_sort(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let o = if args.len() > 1 {
        longint(h.ctx(), &arg(args, 1))?
    } else {
        0
    };
    h.ctx().charge(sort_cost(a.len()))?;
    sort_by_key(&a, o == 1)?;
    Ok(Value::Null)
}

/// `arraySort(a[, f])`: a sorted copy; with a comparator, dispatched on its declared
/// parameter count (2: values, 4: keys and values, other: null).
pub fn array_sort(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let n = a.len();
    h.ctx().charge(sort_cost(n))?;
    let f = arg(args, 1);
    let has_f = args.len() > 1;
    let n_params = if has_f { arity(h, &f) } else { 0 };
    if has_f && n_params != 2 && n_params != 4 {
        return Ok(Value::Null);
    }
    let deep = v1(h);
    let copy = legacy::clone_array(h.ctx(), &a, 1, deep, 0)?;
    let in_order = copy.is_in_order();
    // Oracle: only the comparator-less form charges the sort a second time.
    if !has_f {
        h.ctx().charge(sort_cost(n))?;
    }
    let mut entries = copy.entries();
    if !has_f {
        let v1 = v1(h);
        sort_entries(&mut entries, |x, y| {
            Ok(ord_i32(value_order(&x.1, &y.1, v1)))
        })?;
        install_reindexed(h.ctx(), &copy, entries)?;
        return Ok(Value::Legacy(copy));
    }
    sort_entries(&mut entries, |x, y| {
        let r = if n_params == 2 {
            h.call(&f, &[x.1.clone(), y.1.clone()])?
        } else {
            h.call(&f, &[x.0.clone(), x.1.clone(), y.0.clone(), y.1.clone()])?
        };
        int32(h.ctx(), &r)
    })?;
    if in_order {
        install_reindexed(h.ctx(), &copy, entries)?;
    } else {
        copy.replace_entries(entries, false)?;
    }
    Ok(Value::Legacy(copy))
}

// ---------------------------------------------------------------------------------------------
// Searching and aggregation

/// `search(a, v[, start])`: key of the first match, else null.
pub fn search(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let v = arg(args, 1);
    if args.len() < 3 {
        return Ok(legacy::search(h.ctx(), &a, &v)?.unwrap_or_default());
    }
    // Oracle: the 3-argument form has no dynamic charge.
    let start = longint(h.ctx(), &arg(args, 2))?;
    let entries = a.entries();
    for (i, (k, e)) in entries.iter().enumerate() {
        if (i as i64) < start {
            continue;
        }
        if e.type_id() == v.type_id() && loose_eq(h.ctx(), e, &v)? {
            return Ok(k.clone());
        }
    }
    Ok(Value::Null)
}

/// `inArray(a, v)`: some value loosely equal to `v`.
pub fn in_array(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let v = arg(args, 1);
    h.ctx().charge_unchecked(1);
    let values = a.values();
    for (i, e) in values.iter().enumerate() {
        if loose_eq(h.ctx(), e, &v)? {
            h.ctx().charge(i as i64)?;
            return Ok(Value::Bool(true));
        }
    }
    h.ctx().charge(values.len() as i64)?;
    Ok(Value::Bool(false))
}

/// `join(a, sep)`: values through the internal string form (`C(1 + 2n)`).
pub fn join(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let sep = to_lstr(h, &arg(args, 1))?;
    let values = a.values();
    h.ctx().charge(1 + 2 * values.len() as i64)?;
    let mut out: Vec<u16> = Vec::new();
    for (i, v) in values.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(sep.units());
        }
        out.extend_from_slice(to_lstr(h, v)?.units());
        if out.len() > MAX_STRING_LENGTH {
            return Err(string_too_long(out.len()));
        }
    }
    crate::render::string_ops(h.ctx(), out.len())?;
    Ok(Value::Str(LStr::from_units(out)))
}

/// `sum(a)`: sum of `real(value)` (`C(1 + 2n)`).
pub fn sum(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let values = a.values();
    h.ctx().charge(1 + 2 * values.len() as i64)?;
    let mut s = 0.0;
    for v in &values {
        s += real(h.ctx(), v)?;
    }
    Ok(Value::Real(s))
}

/// `average(a)`: mean of `real(value)`, 0.0 when empty.
pub fn average(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let values = a.values();
    h.ctx().charge(1 + 2 * values.len() as i64)?;
    let mut s = 0.0;
    for v in &values {
        s += real(h.ctx(), v)?;
    }
    if values.is_empty() || s == 0.0 {
        return Ok(Value::Real(0.0));
    }
    Ok(Value::Real(s / values.len() as f64))
}

fn min_max(h: &mut dyn Host, args: &[Value], want: i32) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let values = a.values();
    h.ctx().charge(1 + 2 * values.len() as i64)?;
    let r = pick_minmax(&values, want);
    clone_value(h.ctx(), &r, 1)
}

/// `arrayMin(a)`.
pub fn array_min(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    min_max(h, args, -1)
}

/// `arrayMax(a)`.
pub fn array_max(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    min_max(h, args, 1)
}

// ---------------------------------------------------------------------------------------------
// Higher-order functions

/// Calls a legacy callback with `(value)` or `(key, value)`; in v1 the value is passed as
/// the element cell (an `@` parameter aliases it).
fn call_kv(
    h: &mut dyn Host,
    f: &Value,
    a: &Rc<LegacyArray>,
    with_key: bool,
    k: &Value,
    v: &Value,
) -> Result<Value, RuntimeError> {
    let refs = v1(h);
    if with_key {
        let args = [k.clone(), v.clone()];
        if refs {
            h.call_element(f, &args, 1, Some((a, k)))
        } else {
            h.call(f, &args)
        }
    } else {
        let args = [v.clone()];
        if refs {
            h.call_element(f, &args, 0, Some((a, k)))
        } else {
            h.call(f, &args)
        }
    }
}

/// `arrayMap(a, f)`: `f(key, value)` when f declares at least 2 parameters, else
/// `f(value)`; the result keeps the keys (`C(1 + 2n)`).
pub fn array_map(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let f = arg(args, 1);
    h.ctx().charge(1 + 2 * a.len() as i64)?;
    let with_key = arity(h, &f) >= 2;
    let mut out = Vec::new();
    let mut i = 0;
    while let Some((k, v)) = a.entry_at(i) {
        let r = call_kv(h, &f, &a, with_key, &k, &v)?;
        out.push((k, r));
        i += 1;
    }
    legacy::build_entries(h.ctx(), out)
}

/// `arrayFilter(a, f)`: 1 → `f(value)`, 2 → `f(key, value)`, other → empty; v1 keeps the
/// keys, v2–3 push (`C(1 + 2n)`).
pub fn array_filter(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let f = arg(args, 1);
    h.ctx().charge(1 + 2 * a.len() as i64)?;
    let n = arity(h, &f);
    if n != 1 && n != 2 {
        return legacy::empty(h.ctx());
    }
    let mut out = Vec::new();
    let mut i = 0;
    while let Some((k, v)) = a.entry_at(i) {
        let r = call_kv(h, &f, &a, n == 2, &k, &v)?;
        if truthy(&r) {
            // v1: the (possibly updated) element value.
            let v = if v1(h) { a.get(&k).unwrap_or(v) } else { v };
            out.push((k, v));
        }
        i += 1;
    }
    if v1(h) {
        legacy::build_entries(h.ctx(), out)
    } else {
        legacy::build(h.ctx(), out.into_iter().map(|e| e.1).collect())
    }
}

/// `arrayIter(a, f)`: calls `f` per element (1 or 2 parameters; other: nothing), null
/// (`C(1 + n)`).
pub fn array_iter(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let f = arg(args, 1);
    h.ctx().charge(1 + a.len() as i64)?;
    let n = arity(h, &f);
    if n != 1 && n != 2 {
        return Ok(Value::Null);
    }
    let mut i = 0;
    while let Some((k, v)) = a.entry_at(i) {
        call_kv(h, &f, &a, n == 2, &k, &v)?;
        i += 1;
    }
    Ok(Value::Null)
}

/// `arrayPartition(a, f)`: `[accepted, rejected]`, both keeping keys; other arities give an
/// empty array (`C(1 + 2n)`).
pub fn array_partition(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let f = arg(args, 1);
    h.ctx().charge(1 + 2 * a.len() as i64)?;
    let n = arity(h, &f);
    if n != 1 && n != 2 {
        return legacy::empty(h.ctx());
    }
    let (mut yes, mut no) = (Vec::new(), Vec::new());
    let mut i = 0;
    while let Some((k, v)) = a.entry_at(i) {
        let r = call_kv(h, &f, &a, n == 2, &k, &v)?;
        let v = if v1(h) { a.get(&k).unwrap_or(v) } else { v };
        if truthy(&r) {
            yes.push((k, v));
        } else {
            no.push((k, v));
        }
        i += 1;
    }
    let yes = legacy::build_entries(h.ctx(), yes)?;
    let no = legacy::build_entries(h.ctx(), no)?;
    Ok(Value::Legacy(legacy::literal(h.ctx(), vec![yes, no])?))
}

/// `arrayFoldLeft(a, f, init)`: `acc = f(acc, value)` from the start (`C(1 + 2n)`).
pub fn fold_left(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let f = arg(args, 1);
    h.ctx().charge(1 + 2 * a.len() as i64)?;
    let mut acc = clone_value(h.ctx(), &arg(args, 2), 1)?;
    // Oracle (v1): the accumulator is passed as a cell when the callback returned one.
    let mut cell = false;
    for v in a.values() {
        acc = if cell {
            h.call_element(&f, &[acc, v], 0, None)?
        } else {
            h.call(&f, &[acc, v])?
        };
        cell = v1(h) && h.returned_cell();
    }
    Ok(acc)
}

/// `arrayFoldRight(a, f, init)`: `acc = f(value, acc)` from the end (`C(1 + 2n)`).
pub fn fold_right(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let f = arg(args, 1);
    h.ctx().charge(1 + 2 * a.len() as i64)?;
    let mut acc = clone_value(h.ctx(), &arg(args, 2), 1)?;
    let mut cell = false;
    for v in a.values().into_iter().rev() {
        acc = if cell {
            h.call_element(&f, &[v, acc], 1, None)?
        } else {
            h.call(&f, &[v, acc])?
        };
        cell = v1(h) && h.returned_cell();
    }
    Ok(acc)
}

fn flatten_into(
    h: &mut dyn Host,
    a: &LegacyArray,
    depth: i64,
    out: &mut Vec<Value>,
) -> Result<(), RuntimeError> {
    let values = a.values();
    h.ctx().charge(1 + 2 * values.len() as i64)?;
    for v in values {
        match &v {
            Value::Legacy(inner) if depth > 0 => flatten_into(h, inner, depth - 1, out)?,
            // The pushes copy in v1.
            _ => out.push(store_copy(h, &v)?),
        }
    }
    Ok(())
}

/// `arrayFlatten(a[, depth = 1])`.
pub fn array_flatten(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let depth = if args.len() > 1 {
        longint(h.ctx(), &arg(args, 1))?
    } else {
        1
    };
    let mut out = Vec::new();
    flatten_into(h, &a, depth, &mut out)?;
    legacy::build(h.ctx(), out)
}

/// `arrayConcat(a, b)`: `a + b`.
pub fn array_concat(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let b = larr(h, args, 1)?;
    legacy::add(h.ctx(), &Value::Legacy(a), &Value::Legacy(b))
}

/// `subArray(a, s, e)`: positions s..e inclusive, values copied; null when out of range.
pub fn sub_array(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let a = larr(h, args, 0)?;
    let s = longint(h.ctx(), &arg(args, 1))?;
    let e = longint(h.ctx(), &arg(args, 2))?;
    h.ctx().charge(1 + (e - s).max(0))?;
    if s < 0 || e < s || e >= a.len() as i64 {
        return Ok(Value::Null);
    }
    let ram = h.ctx().ram.clone();
    let r = LegacyArray::new(&ram)?;
    for i in s..=e {
        let v = a.value_at(i as usize).unwrap_or_default();
        let v = if v1(h) {
            legacy::v1_copy(h.ctx(), &v)?
        } else {
            v
        };
        h.ctx().charge(1)?;
        legacy::push(h.ctx(), &r, v)?;
    }
    Ok(Value::Legacy(r))
}
