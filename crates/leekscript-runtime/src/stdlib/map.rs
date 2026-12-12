//! Map functions (stdlib §7, v4+; charges operations §3.5). Keys use native equality;
//! callbacks receive `(value, key, map)`; structural modification of the map from a callback
//! is the fatal `MODIFICATION_DURING_ITERATION`.

use std::rc::Rc;

use crate::access::MapCursor;
use crate::convert::truthy;
use crate::ctx::Host;
use crate::error::RuntimeError;
use crate::operators::{map_merge, strict_eq};
use crate::value::{Array, Map, Set, Value};

use super::array::{pick_minmax, real_sum};
use super::{arg, fn_param, map_param};

fn new_map(h: &mut dyn Host) -> Result<Rc<Map>, RuntimeError> {
    let ram = h.ctx().ram.clone();
    Map::new(&ram)
}

fn empty_map(h: &mut dyn Host) -> Result<Value, RuntimeError> {
    Ok(Value::Map(new_map(h)?))
}

fn new_array(h: &mut dyn Host, items: Vec<Value>) -> Result<Value, RuntimeError> {
    let ram = h.ctx().ram.clone();
    Ok(Value::Array(Array::from_vec(&ram, items)?))
}

/// `mapSize(m)`.
pub fn size(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(
        map_param(h, args, 0)?.map_or(0, |m| m.len() as i64),
    ))
}

/// `mapIsEmpty(m)`.
pub fn is_empty(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Bool(
        map_param(h, args, 0)?.is_some_and(|m| m.is_empty()),
    ))
}

/// `mapGet(m, key[, default])`: `U(2)` without default.
pub fn get(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    let key = arg(args, 1);
    if args.len() < 3 {
        h.ctx().charge_unchecked(2);
        return Ok(m.get(&key).unwrap_or_default());
    }
    Ok(match m.get(&key) {
        Some(v) => v,
        None => arg(args, 2),
    })
}

/// `mapPut(m, key, value)`: `U(3)`; returns the value (v4) or the previous value (v5).
pub fn put(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge_unchecked(3);
    let v = arg(args, 2);
    let prev = m.insert(arg(args, 1), v.clone())?;
    Ok(if h.ctx().v(5) {
        prev.unwrap_or_default()
    } else {
        v
    })
}

/// `mapPutAll(m, other)`: `C(1 + 3·n_other)`, overwriting.
pub fn put_all(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    let Some(o) = map_param(h, args, 1)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + 3 * o.len() as i64)?;
    for (k, v) in o.entries() {
        m.insert(k, v)?;
    }
    Ok(Value::Null)
}

/// `mapMerge(a, b)`: `C(3(n_a + n_b))`, left side wins.
pub fn merge(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(a) = map_param(h, args, 0)? else {
        return empty_map(h);
    };
    let Some(b) = map_param(h, args, 1)? else {
        return empty_map(h);
    };
    h.ctx().charge(3 * (a.len() + b.len()) as i64)?;
    let ram = h.ctx().ram.clone();
    Ok(Value::Map(map_merge(&ram, &a, &b)?))
}

/// `mapRemove(m, key)`.
pub fn remove(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    Ok(m.remove(&arg(args, 1)).unwrap_or_default())
}

/// `mapRemoveAll(m, value)`: `C(1 + 2n)`.
pub fn remove_all(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + 2 * m.len() as i64)?;
    let v = arg(args, 1);
    // v5: the same equality as `mapSearch` (`1 == 1.0`); before, Java `equals`.
    let loose = h.ctx().v(5);
    for (k, val) in m.entries() {
        let found = if loose {
            crate::operators::strict_eq(h.ctx(), &val, &v)?
        } else {
            crate::operators::value_equals(h.ctx(), &val, &v)
        };
        if found {
            m.remove_unbilled(&k);
        }
    }
    Ok(Value::Null)
}

/// `mapReplace(m, key, value)`: only for present keys; returns the previous value.
pub fn replace(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    Ok(m.replace_existing(&arg(args, 1), arg(args, 2))
        .unwrap_or_default())
}

/// `mapReplaceAll(m, other)`: `C(1 + 2n)`.
pub fn replace_all(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    let Some(o) = map_param(h, args, 1)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + 2 * m.len() as i64)?;
    for (k, v) in o.entries() {
        m.replace_existing(&k, v);
    }
    Ok(Value::Null)
}

/// `mapFill(m, value)`: `C(1 + 2n)`.
pub fn fill(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + 2 * m.len() as i64)?;
    m.fill(&arg(args, 1));
    Ok(Value::Null)
}

/// `mapClear(m)`: returns `m`.
pub fn clear(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return empty_map(h);
    };
    m.clear();
    Ok(Value::Map(m))
}

/// `mapKeys(m)`: `C(1 + n)`.
pub fn keys(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return new_array(h, Vec::new());
    };
    h.ctx().charge(1 + m.len() as i64)?;
    new_array(h, m.keys())
}

/// `mapValues(m)`: `C(1 + n)`.
pub fn values(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return new_array(h, Vec::new());
    };
    h.ctx().charge(1 + m.len() as i64)?;
    new_array(h, m.values())
}

/// `mapKeySet(m)`: `C(1 + 2n)`.
pub fn key_set(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let ram = h.ctx().ram.clone();
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(Value::Set(Set::new(&ram)?));
    };
    h.ctx().charge(1 + 2 * m.len() as i64)?;
    Ok(Value::Set(Set::from_values(&ram, m.keys())?))
}

/// `mapContainsKey(m, key)`.
pub fn contains_key(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool(m.contains_key(&arg(args, 1))))
}

/// `mapContains(m, value)`: Java equality ([`crate::operators::value_equals`]), `C(1 + 2n)`.
pub fn contains(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(Value::Bool(false));
    };
    h.ctx().charge(1 + 2 * m.len() as i64)?;
    let v = arg(args, 1);
    for e in m.values() {
        if crate::operators::value_equals(h.ctx(), &v, &e) {
            return Ok(Value::Bool(true));
        }
    }
    Ok(Value::Bool(false))
}

/// `mapSearch(m, value)`: strict equality; `U(1)` then `C(2i)` / `C(2n)`.
pub fn search(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    let v = arg(args, 1);
    h.ctx().charge_unchecked(1);
    let entries = m.entries();
    for (i, (k, val)) in entries.iter().enumerate() {
        if strict_eq(h.ctx(), &v, val)? {
            h.ctx().charge(2 * i as i64)?;
            return Ok(k.clone());
        }
    }
    h.ctx().charge(2 * entries.len() as i64)?;
    Ok(Value::Null)
}

/// `mapSum(m)`: `C(1 + 3n)`.
pub fn sum(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(Value::Real(0.0));
    };
    h.ctx().charge(1 + 3 * m.len() as i64)?;
    Ok(Value::Real(real_sum(h, &m.values())?))
}

/// `mapAverage(m)`: `C(1 + 3n)`; 0.0 when the sum is 0.
pub fn average(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(Value::Real(0.0));
    };
    h.ctx().charge(1 + 3 * m.len() as i64)?;
    let vals = m.values();
    let s = real_sum(h, &vals)?;
    Ok(Value::Real(if s == 0.0 {
        0.0
    } else {
        s / vals.len() as f64
    }))
}

/// `mapMin(m)`: `C(1 + 3n)`.
pub fn min(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + 3 * m.len() as i64)?;
    Ok(pick_minmax(&m.values(), -1, h.ctx().v(5)))
}

/// `mapMax(m)`: `C(1 + 3n)`.
pub fn max(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + 3 * m.len() as i64)?;
    Ok(pick_minmax(&m.values(), 1, h.ctx().v(5)))
}

fn map_and_fn(h: &mut dyn Host, args: &[Value]) -> Result<Option<(Rc<Map>, Value)>, RuntimeError> {
    let Some(m) = map_param(h, args, 0)? else {
        return Ok(None);
    };
    let Some(f) = fn_param(h, args, 1)? else {
        return Ok(None);
    };
    Ok(Some((m, f)))
}

fn call_vkm(
    h: &mut dyn Host,
    f: &Value,
    v: Value,
    k: Value,
    m: &Rc<Map>,
) -> Result<Value, RuntimeError> {
    h.call(f, &[v, k, Value::Map(m.clone())])
}

/// `mapIter(m, f)`: `C(1 + 2n)`.
pub fn iter(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some((m, f)) = map_and_fn(h, args)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + 2 * m.len() as i64)?;
    let mut c = MapCursor::new(m.clone());
    while let Some((k, v)) = c.next_entry()? {
        call_vkm(h, &f, v, k, &m)?;
    }
    Ok(Value::Null)
}

/// `mapMap(m, f)`: `C(1 + 3n)`.
pub fn map(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some((m, f)) = map_and_fn(h, args)? else {
        return empty_map(h);
    };
    h.ctx().charge(1 + 3 * m.len() as i64)?;
    let out = new_map(h)?;
    let mut c = MapCursor::new(m.clone());
    while let Some((k, v)) = c.next_entry()? {
        let r = call_vkm(h, &f, v, k.clone(), &m)?;
        // Oracle: each insertion into the result is a map put, `U(3)`.
        h.ctx().charge_unchecked(3);
        out.insert(k, r)?;
    }
    Ok(Value::Map(out))
}

/// `mapFilter(m, f)`: `C(1 + 3n)`.
pub fn filter(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some((m, f)) = map_and_fn(h, args)? else {
        return empty_map(h);
    };
    h.ctx().charge(1 + 3 * m.len() as i64)?;
    let out = new_map(h)?;
    let mut c = MapCursor::new(m.clone());
    while let Some((k, v)) = c.next_entry()? {
        if truthy(&call_vkm(h, &f, v.clone(), k.clone(), &m)?) {
            // Oracle: each insertion into the result is a map put, `U(3)`.
            h.ctx().charge_unchecked(3);
            out.insert(k, v)?;
        }
    }
    Ok(Value::Map(out))
}

fn every_some(h: &mut dyn Host, args: &[Value], every: bool) -> Result<Value, RuntimeError> {
    let Some((m, f)) = map_and_fn(h, args)? else {
        return Ok(Value::Bool(false));
    };
    h.ctx().charge_unchecked(1);
    let mut c = MapCursor::new(m.clone());
    let mut i = 0i64;
    while let Some((k, v)) = c.next_entry()? {
        let t = truthy(&call_vkm(h, &f, v, k, &m)?);
        if t != every {
            h.ctx().charge(2 * i)?;
            return Ok(Value::Bool(!every));
        }
        i += 1;
    }
    h.ctx().charge(2 * m.len() as i64)?;
    Ok(Value::Bool(every))
}

/// `mapEvery(m, f)`.
pub fn every(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    every_some(h, args, true)
}

/// `mapSome(m, f)`.
pub fn some(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    every_some(h, args, false)
}

/// `mapFold(m, f, init)`: `acc = f(acc, value, key, m)`, `C(1 + 3n)`.
pub fn fold(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some((m, f)) = map_and_fn(h, args)? else {
        return Ok(Value::Null);
    };
    h.ctx().charge(1 + 3 * m.len() as i64)?;
    let mut acc = arg(args, 2);
    let mut c = MapCursor::new(m.clone());
    while let Some((k, v)) = c.next_entry()? {
        acc = h.call(&f, &[acc, v, k, Value::Map(m.clone())])?;
    }
    Ok(acc)
}
