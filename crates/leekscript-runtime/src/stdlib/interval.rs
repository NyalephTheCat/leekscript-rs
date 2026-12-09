//! Interval functions (stdlib §9; charges operations §3.8). Wrong-type interval arguments
//! silently give the default value.

use std::rc::Rc;

use crate::convert::{bound_to_real, real};
use crate::ctx::{Host, log_error};
use crate::error::{ErrorCode, RuntimeError};
use crate::operators::interval_contains;
use crate::value::{Bounds, Interval, Set, Value};

use super::{arg, interval_param};

fn bool_fn(args: &[Value], f: fn(&Interval) -> bool) -> Result<Value, RuntimeError> {
    Ok(Value::Bool(interval_param(args, 0)?.is_some_and(|i| f(&i))))
}

/// `intervalMin(i)`: `from` as stored.
pub fn min(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(match interval_param(args, 0)? {
        Some(i) => match i.bounds {
            Bounds::Int(f, _) => Value::Int(f),
            Bounds::Real(f, _) => Value::Real(f),
        },
        None => Value::Real(0.0),
    })
}

/// `intervalMax(i)`: `to` as stored.
pub fn max(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(match interval_param(args, 0)? {
        Some(i) => match i.bounds {
            Bounds::Int(_, t) => Value::Int(t),
            Bounds::Real(_, t) => Value::Real(t),
        },
        None => Value::Real(0.0),
    })
}

/// `intervalMin` through a function value: integer default (stdlib §1.6).
pub fn min_value(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    match interval_param(args, 0)? {
        Some(_) => min(h, args),
        None => Ok(Value::Int(0)),
    }
}

/// `intervalMax` through a function value: integer default.
pub fn max_value(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    match interval_param(args, 0)? {
        Some(_) => max(h, args),
        None => Ok(Value::Int(0)),
    }
}

/// `intervalSize(i)`: the span `to − from`.
pub fn size(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(match interval_param(args, 0)? {
        Some(i) => i.size(),
        None => Value::Real(0.0),
    })
}

/// `intervalIsEmpty(i)`.
pub fn is_empty(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    bool_fn(args, Interval::is_empty)
}
/// `intervalIsBounded(i)`.
pub fn is_bounded(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    bool_fn(args, Interval::is_bounded)
}
/// `intervalIsLeftBounded(i)`.
pub fn is_left_bounded(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    bool_fn(args, Interval::is_left_bounded)
}
/// `intervalIsRightBounded(i)`.
pub fn is_right_bounded(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    bool_fn(args, Interval::is_right_bounded)
}
/// `intervalIsClosed(i)`.
pub fn is_closed(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    bool_fn(args, |i| i.left_closed && i.right_closed)
}
/// `intervalIsLeftClosed(i)`.
pub fn is_left_closed(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    bool_fn(args, |i| i.left_closed)
}
/// `intervalIsRightClosed(i)`.
pub fn is_right_closed(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    bool_fn(args, |i| i.right_closed)
}

/// `intervalContains(i, x)`.
pub fn contains(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(i) = interval_param(args, 0)? else {
        return Ok(Value::Bool(false));
    };
    Ok(Value::Bool(interval_contains(h.ctx(), &i, &arg(args, 1))?))
}

/// `intervalAverage(i)`.
pub fn average(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(i) = interval_param(args, 0)? else {
        return Ok(Value::Real(0.0));
    };
    if i.is_empty() {
        return Ok(Value::Real(f64::NAN));
    }
    Ok(Value::Real(
        match (i.is_left_bounded(), i.is_right_bounded()) {
            (true, true) => match i.bounds {
                Bounds::Int(..) => {
                    let (f, l) = (i.first_int().unwrap_or(0), i.last_int().unwrap_or(0));
                    f.wrapping_add(l) as f64 / 2.0
                }
                Bounds::Real(f, t) => (f + t) / 2.0,
            },
            (true, false) => f64::INFINITY,
            (false, true) => f64::NEG_INFINITY,
            (false, false) => f64::NAN,
        },
    ))
}

fn to_real_interval(i: &Interval) -> Interval {
    let (f, t) = bound_to_real(&i.bounds);
    Interval {
        bounds: Bounds::Real(f, t),
        left_closed: i.left_closed,
        right_closed: i.right_closed,
    }
}

fn combine_like(h: &mut dyn Host, args: &[Value], intersect: bool) -> Result<Value, RuntimeError> {
    let (Some(a), Some(b)) = (interval_param(args, 0)?, interval_param(args, 1)?) else {
        h.ctx().ram.next_object_id();
        return Ok(Value::Interval(Rc::new(Interval::empty_int())));
    };
    let both_int = a.is_int() && b.is_int();
    let (a, b) = if both_int {
        ((*a).clone(), (*b).clone())
    } else {
        (to_real_interval(&a), to_real_interval(&b))
    };
    let result = if intersect {
        if a.is_empty() {
            a
        } else if b.is_empty() {
            b
        } else {
            intersect_or_combine(&a, &b, true)
        }
    } else if a.is_empty() {
        b
    } else if b.is_empty() {
        a
    } else {
        intersect_or_combine(&a, &b, false)
    };
    h.ctx().ram.next_object_id();
    Ok(Value::Interval(Rc::new(result)))
}

fn intersect_or_combine(a: &Interval, b: &Interval, intersect: bool) -> Interval {
    // Comparisons on the stored bounds (both of the same kind here).
    let (af, at) = bound_to_real(&a.bounds);
    let (bf, bt) = bound_to_real(&b.bounds);
    let a_from_lt = match (a.bounds, b.bounds) {
        (Bounds::Int(x, _), Bounds::Int(y, _)) => x < y,
        _ => af < bf,
    };
    let a_to_lt = match (a.bounds, b.bounds) {
        (Bounds::Int(_, x), Bounds::Int(_, y)) => x < y,
        _ => at < bt,
    };
    let (left_closed, right_closed) = if intersect {
        (
            if a_from_lt {
                b.left_closed
            } else {
                a.left_closed
            },
            if a_to_lt {
                a.right_closed
            } else {
                b.right_closed
            },
        )
    } else {
        (
            if a_from_lt {
                a.left_closed
            } else {
                b.left_closed
            },
            if a_to_lt {
                b.right_closed
            } else {
                a.right_closed
            },
        )
    };
    let bounds = match (a.bounds, b.bounds) {
        (Bounds::Int(x1, y1), Bounds::Int(x2, y2)) => {
            if intersect {
                Bounds::Int(x1.max(x2), y1.min(y2))
            } else {
                Bounds::Int(x1.min(x2), y1.max(y2))
            }
        }
        _ => {
            if intersect {
                Bounds::Real(af.max(bf), at.min(bt))
            } else {
                Bounds::Real(af.min(bf), at.max(bt))
            }
        }
    };
    Interval {
        bounds,
        left_closed,
        right_closed,
    }
}

/// `intervalIntersection(a, b)`.
pub fn intersection(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    combine_like(h, args, true)
}

/// `intervalCombine(a, b)`.
pub fn combine(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    combine_like(h, args, false)
}

/// Elements of an interval for `intervalToArray` / `intervalToSet`; `None` after logging
/// `CANNOT_ITERATE_UNBOUNDED_INTERVAL`.
fn elements(
    h: &mut dyn Host,
    i: &Rc<Interval>,
    step: &Value,
    as_set: bool,
) -> Result<Option<Vec<Value>>, RuntimeError> {
    if !i.is_bounded() {
        log_error(
            h,
            ErrorCode::CannotIterateUnboundedInterval,
            &[Value::Interval(i.clone())],
        )?;
        return Ok(None);
    }
    let ram = h.ctx().ram.clone();
    let mut out = Vec::new();
    let mut ram_used = 0i64;
    let mut push = |v: Value, out: &mut Vec<Value>| -> Result<(), RuntimeError> {
        // RAM grows with the result while building (checked).
        ram.alloc(1)?;
        ram_used += 1;
        out.push(v);
        Ok(())
    };
    let res = (|| -> Result<(), RuntimeError> {
        match (i.bounds, step) {
            (Bounds::Int(..), s) if !matches!(s, Value::Real(_)) => {
                let mut s = if step.is_null() {
                    1
                } else {
                    crate::convert::longint(h.ctx(), step)?
                };
                if s == 0 {
                    s = 1;
                }
                let (first, last) = (i.first_int().unwrap_or(0), i.last_int().unwrap_or(-1));
                if first > last {
                    return Ok(());
                }
                if s > 0 {
                    let mut x = first;
                    while x <= last {
                        push(Value::Int(x), &mut out)?;
                        match x.checked_add(s) {
                            Some(n) => x = n,
                            None => break,
                        }
                    }
                } else {
                    let mut x = last;
                    while x >= first {
                        push(Value::Int(x), &mut out)?;
                        match x.checked_add(s) {
                            Some(n) => x = n,
                            None => break,
                        }
                    }
                }
            }
            (Bounds::Int(..), _) => {
                let mut s = real(h.ctx(), step)?;
                if s == 0.0 {
                    s = 1.0;
                }
                let (first, last) = (
                    i.first_int().unwrap_or(0) as f64,
                    i.last_int().unwrap_or(-1) as f64,
                );
                real_loop(first, last, s, as_set, &mut |v| push(v, &mut out))?;
            }
            (Bounds::Real(f, t), _) => {
                let mut s = if step.is_null() {
                    1.0
                } else {
                    real(h.ctx(), step)?
                };
                if s == 0.0 {
                    s = 1.0;
                }
                real_loop(f, t, s, as_set, &mut |v| push(v, &mut out))?;
            }
        }
        Ok(())
    })();
    ram.free(ram_used);
    res?;
    Ok(Some(out))
}

fn real_loop(
    from: f64,
    to: f64,
    step: f64,
    stop_on_stall: bool,
    push: &mut dyn FnMut(Value) -> Result<(), RuntimeError>,
) -> Result<(), RuntimeError> {
    if step > 0.0 {
        let mut x = from;
        while x <= to {
            push(Value::Real(x))?;
            if stop_on_stall && x + step == x {
                break;
            }
            x += step;
        }
    } else {
        let mut x = to;
        while x >= from {
            push(Value::Real(x))?;
            if stop_on_stall && x + step == x {
                break;
            }
            x += step;
        }
    }
    Ok(())
}

fn to_array_impl(h: &mut dyn Host, i: &Rc<Interval>, step: &Value) -> Result<Value, RuntimeError> {
    let Some(items) = elements(h, i, step, false)? else {
        return Ok(Value::Null);
    };
    let n = items.len() as i64;
    let a = crate::legacy::list(h, items)?;
    h.ctx().charge(2 * n)?;
    Ok(a)
}

fn to_set_impl(h: &mut dyn Host, i: &Rc<Interval>, step: &Value) -> Result<Value, RuntimeError> {
    let Some(items) = elements(h, i, step, true)? else {
        return Ok(Value::Null);
    };
    let ram = h.ctx().ram.clone();
    let s = Set::from_values(&ram, items)?;
    let n = s.len() as i64;
    h.ctx().charge(2 * n)?;
    Ok(Value::Set(s))
}

/// `intervalToArray(i[, step])`.
pub fn to_array(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(i) = interval_param(args, 0)? else {
        return super::empty_array(h);
    };
    to_array_impl(h, &i, &arg(args, 1))
}

/// `intervalToSet(i[, step])`.
pub fn to_set(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(i) = interval_param(args, 0)? else {
        let ram = h.ctx().ram.clone();
        return Ok(Value::Set(Set::new(&ram)?));
    };
    to_set_impl(h, &i, &arg(args, 1))
}

/// `intervalToArray` through a function value: the merged versions fall back to the real
/// implementation (stdlib §1.6: `intervalToArray([1..5], 2)` gives reals).
pub fn to_array_value(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(i) = interval_param(args, 0)? else {
        return super::empty_array(h);
    };
    let r = Rc::new(to_real_interval(&i));
    let step = match arg(args, 1) {
        Value::Null => Value::Real(1.0),
        other => Value::Real(real(h.ctx(), &other)?),
    };
    to_array_impl(h, &r, &step)
}

/// `intervalToSet` through a function value (real implementation).
pub fn to_set_value(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let Some(i) = interval_param(args, 0)? else {
        let ram = h.ctx().ram.clone();
        return Ok(Value::Set(Set::new(&ram)?));
    };
    let r = Rc::new(to_real_interval(&i));
    let step = match arg(args, 1) {
        Value::Null => Value::Real(1.0),
        other => Value::Real(real(h.ctx(), &other)?),
    };
    to_set_impl(h, &r, &step)
}
