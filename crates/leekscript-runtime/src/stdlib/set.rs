//! Set functions (stdlib §8; charges operations §3.6). Elements use native equality;
//! callbacks receive `(element, set)`; wrong-type set arguments silently give the default.

use std::rc::Rc;

use crate::access::SetCursor;
use crate::convert::truthy;
use crate::ctx::Host;
use crate::error::RuntimeError;
use crate::value::{Map, Set, Value};

use super::array::{pick_minmax, real_sum};
use super::{arg, fn_param, set_param};

fn new_set(h: &mut dyn Host) -> Result<Rc<Set>, RuntimeError> {
    let ram = h.ctx().ram.clone();
    Set::new(&ram)
}

fn empty_set(h: &mut dyn Host) -> Result<Value, RuntimeError> {
    Ok(Value::Set(new_set(h)?))
}

/// `setPut(s, v)`: true iff added.
pub fn put(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(s) = set_param(args, 0)? else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool(s.insert(arg(args, 1))?))
}

/// `setPutAll(s, other)`: `C(1 + n_other)`.
pub fn put_all(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let (Some(s), Some(o)) = (set_param(args, 0)?, set_param(args, 1)?) else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + o.len() as i64)?;
    for v in o.values() {
        s.insert(v)?;
    }
    Ok(Value::Null)
}

/// `setRemove(s, v)`: true iff it was present.
pub fn remove(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(s) = set_param(args, 0)? else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool(s.remove(&arg(args, 1))))
}

/// `setClear(s)`: returns `s`.
pub fn clear(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(s) = set_param(args, 0)? else {
        return empty_set(h);
    };
    s.clear();
    Ok(Value::Set(s))
}

/// `setContains(s, v)`.
pub fn contains(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(s) = set_param(args, 0)? else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool(s.contains(&arg(args, 1))))
}

/// `setSize(s)`.
pub fn size(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(
        set_param(args, 0)?.map_or(0, |s| s.len() as i64),
    ))
}

/// `setIsEmpty(s)`.
pub fn is_empty(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Bool(
        set_param(args, 0)?.is_some_and(|s| s.is_empty()),
    ))
}

/// `setIsSubsetOf(a, b)`: `C(2·n_a)`.
pub fn is_subset_of(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let (Some(a), Some(b)) = (set_param(args, 0)?, set_param(args, 1)?) else {
        return Ok(Value::Bool(false));
    };
    h.ctx().charge(2 * a.len() as i64)?;
    Ok(Value::Bool(a.values().iter().all(|v| b.contains(v))))
}

fn binary(
    h: &mut dyn Host,
    args: &[Value],
    factor: i64,
    f: fn(&Set, &Set) -> Vec<Value>,
) -> Result<Value, RuntimeError> {
    let (Some(a), Some(b)) = (set_param(args, 0)?, set_param(args, 1)?) else {
        return empty_set(h);
    };
    h.ctx().charge(factor * (a.len() + b.len()) as i64)?;
    let items = f(&a, &b);
    let ram = h.ctx().ram.clone();
    Ok(Value::Set(Set::from_values(&ram, items)?))
}

/// `setUnion(a, b)`: `C(2(n_a + n_b))`.
pub fn union(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    binary(h, args, 2, |a, b| {
        let mut v = a.values();
        v.extend(b.values());
        v
    })
}

/// `setIntersection(a, b)`: a copy of `a` (each element's lookup billed), then every element
/// looked up in `b` (billed again).
pub fn intersection(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let (Some(a), Some(b)) = (set_param(args, 0)?, set_param(args, 1)?) else {
        return empty_set(h);
    };
    h.ctx().charge(2 * (a.len() + b.len()) as i64)?;
    let ram = h.ctx().ram.clone();
    let values = a.values();
    Set::bill_keys(&ram, &values);
    let kept = values.into_iter().filter(|v| b.contains(v)).collect();
    Ok(Value::Set(Set::from_values_unbilled(&ram, kept)?))
}

/// `setDifference(a, b)`: a copy of `a` (billed), then Java's `removeAll`: the smaller side is
/// walked, `b`'s elements removed from the copy when the copy is larger, else the copy's
/// elements looked up in `b` (billed either way).
pub fn difference(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let (Some(a), Some(b)) = (set_param(args, 0)?, set_param(args, 1)?) else {
        return empty_set(h);
    };
    h.ctx().charge(2 * (a.len() + b.len()) as i64)?;
    let ram = h.ctx().ram.clone();
    let values = a.values();
    Set::bill_keys(&ram, &values);
    if a.len() > b.len() {
        Set::bill_keys(&ram, &b.values());
    } else {
        Set::bill_keys(&ram, &values);
    }
    let kept = values
        .into_iter()
        .filter(|v| !b.contains_unbilled(v))
        .collect();
    Ok(Value::Set(Set::from_values_unbilled(&ram, kept)?))
}

/// `setDisjunction(a, b)`: symmetric difference, `C(4(n_a + n_b))`.
pub fn disjunction(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    binary(h, args, 4, |a, b| {
        let mut v: Vec<Value> = a.values().into_iter().filter(|x| !b.contains(x)).collect();
        v.extend(b.values().into_iter().filter(|x| !a.contains(x)));
        v
    })
}

fn set_and_fn(h: &mut dyn Host, args: &[Value]) -> Result<Option<(Rc<Set>, Value)>, RuntimeError> {
    let Some(s) = set_param(args, 0)? else {
        return Ok(None);
    };
    let Some(f) = fn_param(h, args, 1)? else {
        return Ok(None);
    };
    Ok(Some((s, f)))
}

/// `setFilter(s, f)`: `C(1 + 3n)`.
pub fn filter(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some((s, f)) = set_and_fn(h, args)? else {
        return empty_set(h);
    };
    h.ctx().charge(1 + 3 * s.len() as i64)?;
    let out = new_set(h)?;
    let mut c = SetCursor::new(s.clone());
    while let Some(v) = c.next_value()? {
        if truthy(&h.call(&f, &[v.clone(), Value::Set(s.clone())])?) {
            out.insert(v)?;
        }
    }
    Ok(Value::Set(out))
}

/// `setToArray(s)`: `C(2n)`.
pub fn to_array(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(s) = set_param(args, 0)? else {
        return super::empty_array(h);
    };
    h.ctx().charge(2 * s.len() as i64)?;
    // Oracle: the legacy result is built like a literal (pre-sized).
    if !h.ctx().v(4) {
        let a = crate::legacy::literal(h.ctx(), s.values())?;
        return Ok(Value::Legacy(a));
    }
    crate::legacy::list(h, s.values())
}

/// `setSum(s)` (v5): `C(1 + 3n)`.
pub fn sum(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(s) = set_param(args, 0)? else {
        return Ok(Value::Real(0.0));
    };
    h.ctx().charge(1 + 3 * s.len() as i64)?;
    Ok(Value::Real(real_sum(h, &s.values())?))
}

/// `setAverage(s)` (v5).
pub fn average(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(s) = set_param(args, 0)? else {
        return Ok(Value::Real(0.0));
    };
    h.ctx().charge(1 + 3 * s.len() as i64)?;
    let vals = s.values();
    let total = real_sum(h, &vals)?;
    Ok(Value::Real(if total == 0.0 {
        0.0
    } else {
        total / vals.len() as f64
    }))
}

/// `setMin(s)` (v5).
pub fn min(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(s) = set_param(args, 0)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + 3 * s.len() as i64)?;
    Ok(pick_minmax(&s.values(), -1, h.ctx().v(5)))
}

/// `setMax(s)` (v5).
pub fn max(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(s) = set_param(args, 0)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + 3 * s.len() as i64)?;
    Ok(pick_minmax(&s.values(), 1, h.ctx().v(5)))
}

fn every_some(h: &mut dyn Host, args: &[Value], every: bool) -> Result<Value, RuntimeError> {
    let Some((s, f)) = set_and_fn(h, args)? else {
        return Ok(Value::Bool(false));
    };
    h.ctx().charge_unchecked(1);
    let mut c = SetCursor::new(s.clone());
    let mut i = 0i64;
    while let Some(v) = c.next_value()? {
        let t = truthy(&h.call(&f, &[v, Value::Set(s.clone())])?);
        if t != every {
            h.ctx().charge(2 * i)?;
            return Ok(Value::Bool(!every));
        }
        i += 1;
    }
    h.ctx().charge(2 * s.len() as i64)?;
    Ok(Value::Bool(every))
}

/// `setEvery(s, f)` (v5).
pub fn every(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    every_some(h, args, true)
}

/// `setSome(s, f)` (v5).
pub fn some(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    every_some(h, args, false)
}

/// `setFold(s, f, init)` (v5): `acc = f(acc, element, s)`.
pub fn fold(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some((s, f)) = set_and_fn(h, args)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + 3 * s.len() as i64)?;
    let mut acc = arg(args, 2);
    let mut c = SetCursor::new(s.clone());
    while let Some(v) = c.next_value()? {
        acc = h.call(&f, &[acc, v, Value::Set(s.clone())])?;
    }
    Ok(acc)
}

/// `setIter(s, f)` (v5): `C(1 + 2n)`.
pub fn iter(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some((s, f)) = set_and_fn(h, args)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + 2 * s.len() as i64)?;
    let mut c = SetCursor::new(s.clone());
    while let Some(v) = c.next_value()? {
        h.call(&f, &[v, Value::Set(s.clone())])?;
    }
    Ok(Value::Null)
}

/// `setToMap(s)` (v5): `0 → first element, 1 → second, …`, `C(1 + 2n)`.
pub fn to_map(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let ram = h.ctx().ram.clone();
    let Some(s) = set_param(args, 0)? else {
        return Ok(Value::Map(Map::new(&ram)?));
    };
    // Oracle: `C(1 + 5n)`.
    h.ctx().charge(1 + 5 * s.len() as i64)?;
    let entries = s
        .values()
        .into_iter()
        .enumerate()
        .map(|(i, v)| (Value::Int(i as i64), v))
        .collect();
    Ok(Value::Map(Map::from_entries(&ram, entries)?))
}
