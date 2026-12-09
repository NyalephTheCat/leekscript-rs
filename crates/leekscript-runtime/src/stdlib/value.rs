//! Value functions (stdlib §2): `string`, `number`, `typeOf`, `clone`, `unknown`.

use crate::ctx::Host;
use crate::error::RuntimeError;
use crate::numfmt::{parse_java_double, parse_long};
use crate::operators::clone_value;
use crate::render::string_function;
use crate::value::Value;

use super::{arg, int_param};

/// `string(value)`.
pub fn string(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Str(string_function(h, &arg(args, 0))?))
}

/// `number(value)`: numbers unchanged; a string with `.` parsed as real, without `.` as a
/// 64-bit integer; everything else 0.
pub fn number(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(match arg(args, 0) {
        v @ (Value::Int(_) | Value::Real(_) | Value::Big(_)) => v,
        Value::Str(s) => {
            // Parsing reads the whole string: `C(⌊L / 64⌋)` (operations §3.9).
            crate::render::string_ops(h.ctx(), s.len())?;
            if s.units().contains(&(b'.' as u16)) {
                parse_java_double(s.units())
                    .map(Value::Real)
                    .unwrap_or(Value::Int(0))
            } else {
                parse_long(s.units())
                    .map(Value::Int)
                    .unwrap_or(Value::Int(0))
            }
        }
        _ => Value::Int(0),
    })
}

/// `typeOf(value)`.
pub fn type_of(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(arg(args, 0).type_id()))
}

/// `clone(value[, depth])`: depth defaults to 1, truncated to 32 bits.
pub fn clone(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let depth = if args.len() > 1 {
        match int_param(h, args, 1)? {
            Some(d) => d as i32,
            None => return Ok(Value::Null),
        }
    } else {
        1
    };
    clone_value(h.ctx(), &arg(args, 0), depth)
}

/// `unknown(value)`: identity.
pub fn unknown(_h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(arg(args, 0))
}
