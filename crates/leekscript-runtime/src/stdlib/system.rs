//! System functions (stdlib §11), JSON wrappers (§10), colours (§12) and the v5 test
//! asserts (§13).

use crate::ctx::{Host, log_console};
use crate::error::{LogLevel, RuntimeError};
use crate::json::{json_decode, json_encode};
use crate::operators::strict_eq;
use crate::render::{export, to_lstr};
use crate::value::Value;

use super::{arg, int_param, real_param, str_param};

fn debug_level(
    h: &mut dyn Host,
    args: &[Value],
    level: LogLevel,
    color: Option<i32>,
) -> Result<Value, RuntimeError> {
    let s = to_lstr(h, &arg(args, 0))?;
    h.ctx().charge(s.len() as i64)?;
    log_console(h.ctx(), level, s.to_string_lossy(), color);
    Ok(Value::Null)
}

/// `debug(v)`: `C(len(message))`.
pub fn debug(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    debug_level(h, args, LogLevel::Standard, None)
}

/// `debugW(v)`.
pub fn debug_w(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    debug_level(h, args, LogLevel::Warning, None)
}

/// `debugE(v)`.
pub fn debug_e(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    debug_level(h, args, LogLevel::Error, None)
}

/// `debugC(v, color)`: colour truncated to 32 bits.
pub fn debug_c(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let color = int_param(h, args, 1)?.unwrap_or(0) as i32;
    debug_level(h, args, LogLevel::Standard, Some(color))
}

/// `getOperations()`.
pub fn get_operations(h: &mut dyn Host, _args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(h.ctx().ops.operations()))
}

/// `getMaxOperations()`.
pub fn get_max_operations(h: &mut dyn Host, _args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(h.ctx().ops.limit()))
}

/// `getInstructionsCount()`: always 0.
pub fn get_instructions_count(_h: &mut dyn Host, _args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(0))
}

/// `getUsedRAM()`: bytes (units × 8).
pub fn get_used_ram(h: &mut dyn Host, _args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(h.ctx().ram.used() * 8))
}

/// `getUsedDebug()`: the size of the log so far (20 per entry plus its text).
pub fn get_used_debug(h: &mut dyn Host, _args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(h.ctx().log.used as i64))
}

/// `getMaxDebug()`: the log's size budget.
pub fn get_max_debug(h: &mut dyn Host, _args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(h.ctx().log.max as i64))
}

/// `getMaxRAM()`: bytes.
pub fn get_max_ram(h: &mut dyn Host, _args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(h.ctx().ram.limit() * 8))
}

/// Civil date from days since 1970-01-01 (proleptic Gregorian).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn local_parts(h: &mut dyn Host) -> (i64, u32, u32, i64) {
    let c = h.ctx().clock;
    let local_s = c.timestamp_ms.div_euclid(1000) + c.utc_offset_seconds as i64;
    let days = local_s.div_euclid(86_400);
    let secs = local_s.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    (y, m, d, secs)
}

/// `getDate()`: `dd/MM/yyyy` from the injected clock.
pub fn get_date(h: &mut dyn Host, _args: &[Value]) -> Result<Value, RuntimeError> {
    let (y, m, d, _) = local_parts(h);
    Ok(Value::from(format!("{d:02}/{m:02}/{y:04}").as_str()))
}

/// `getTime()`: `HH:mm:ss` from the injected clock.
pub fn get_time(h: &mut dyn Host, _args: &[Value]) -> Result<Value, RuntimeError> {
    let (_, _, _, s) = local_parts(h);
    Ok(Value::from(
        format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60).as_str(),
    ))
}

/// `getTimestamp()`: Unix seconds.
pub fn get_timestamp(h: &mut dyn Host, _args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(h.ctx().clock.timestamp_ms.div_euclid(1000)))
}

/// `getSourceLine()` (normally replaced at compile time): the host's position, or 0.
pub fn get_source_line(h: &mut dyn Host, _args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::Int(h.source_position().map_or(0, |p| p.0)))
}

/// `getSourceFile()` (normally replaced at compile time): the host's position, or `""`.
pub fn get_source_file(h: &mut dyn Host, _args: &[Value]) -> Result<Value, RuntimeError> {
    Ok(Value::from(
        h.source_position().map_or(String::new(), |p| p.1).as_str(),
    ))
}

/// `getSourceLine` through a function value: `C(100)` then the calling position.
pub fn get_source_line_value(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    h.ctx().charge(100)?;
    get_source_line(h, args)
}

/// `getSourceFile` through a function value: `C(100)` then the calling position.
pub fn get_source_file_value(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    h.ctx().charge(100)?;
    get_source_file(h, args)
}

/// `fileRead(path)` with a path computed at run time (a literal path is replaced by the file's
/// text at compile time). Oracle (bcc97d9): `C(1000)` per new path, then the text's length the
/// first time;
/// a missing or too large file is a logged warning (once per path) and null; past 100
/// different paths, one console warning and null. Versions 1–3 return the string `"null"`.
pub fn file_read(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let path = crate::render::to_lstr(h, &arg(args, 0))?.to_string_lossy();
    let from = h.source_position().map(|(_, f)| f).unwrap_or_default();
    read_file(h, &from, &path)
}

/// The argument of a host function with a file argument given a computed path (Java
/// `LeekRuntimeFileContent`): the file read at run time, as `fileRead` reads it. Lowering wraps
/// the path in it; it has no name a program can write.
pub fn runtime_file_content(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    file_read(h, args)
}

/// A run-time file read (`fileRead`, host functions with a file argument): the file's text, or
/// null (`"null"` in versions 1–3) after the failure's report.
pub fn read_file(h: &mut dyn Host, from: &str, path: &str) -> Result<Value, RuntimeError> {
    let mut files = std::mem::take(&mut h.ctx().files);
    let r = {
        let ops = &mut h.ctx().ops;
        files.read(from, path, &mut |n| ops.charge(n))
    };
    h.ctx().files = files;
    let null = |h: &mut dyn Host| {
        if h.ctx().v(4) {
            Value::Null
        } else {
            Value::from("null")
        }
    };
    match r? {
        crate::ctx::FileRead::Found(t) => Ok(Value::from(&*t)),
        crate::ctx::FileRead::NotFound => {
            crate::ctx::log_warning(
                h,
                crate::error::ErrorCode::FileNotFound,
                &[Value::from(path)],
            )?;
            Ok(null(h))
        }
        crate::ctx::FileRead::TooLarge => {
            crate::ctx::log_warning(
                h,
                crate::error::ErrorCode::FileTooLarge,
                &[Value::from(path)],
            )?;
            Ok(null(h))
        }
        crate::ctx::FileRead::Refused => {
            crate::ctx::log_console(
                h.ctx(),
                crate::error::LogLevel::Warning,
                "fileRead / getLoadout : plus de 100 fichiers différents demandés pendant le \
                 combat, les suivants sont refusés"
                    .into(),
                None,
            );
            Ok(null(h))
        }
        crate::ctx::FileRead::Silent => Ok(null(h)),
    }
}

/// `jsonEncode(v)`.
pub fn json_encode_fn(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    json_encode(h, &arg(args, 0))
}

/// `jsonDecode(s)`.
pub fn json_decode_fn(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let s = str_param(h, args, 0)?;
    json_decode(h, &s)
}

/// `getColor(r, g, b)` (and v1–3 `color`): components masked to 8 bits.
pub fn get_color(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let r = int_param(h, args, 0)?.unwrap_or(0);
    let g = int_param(h, args, 1)?.unwrap_or(0);
    let b = int_param(h, args, 2)?.unwrap_or(0);
    Ok(Value::Int(((r & 255) << 16) | ((g & 255) << 8) | (b & 255)))
}

fn component(h: &mut dyn Host, args: &[Value], shift: u32) -> Result<Value, RuntimeError> {
    Ok(Value::Int(
        int_param(h, args, 0)?.map_or(0, |c| (c >> shift) & 255),
    ))
}

/// `getRed(c)`.
pub fn get_red(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    component(h, args, 16)
}
/// `getGreen(c)`.
pub fn get_green(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    component(h, args, 8)
}
/// `getBlue(c)`.
pub fn get_blue(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    component(h, args, 0)
}

fn assert_failed(
    h: &mut dyn Host,
    message: Option<&Value>,
    detail: Option<(Value, Value)>,
) -> Result<Value, RuntimeError> {
    let mut text = String::from("Assertion failed");
    if let Some(m) = message
        && !m.is_null()
    {
        text.push_str(": ");
        text.push_str(&to_lstr(h, m)?.to_string_lossy());
    }
    if let Some((e, a)) = detail {
        let e = export(h, &e)?.to_string_lossy();
        let a = export(h, &a)?.to_string_lossy();
        text.push_str(&format!(" (expected {e}, got {a})"));
    }
    log_console(h.ctx(), LogLevel::Error, text, None);
    Ok(Value::Bool(false))
}

/// `assert(condition[, message])` (v5).
pub fn assert(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    if crate::convert::truthy(&arg(args, 0)) {
        return Ok(Value::Bool(true));
    }
    assert_failed(h, args.get(1), None)
}

/// `assertEquals(expected, actual[, message])` (v5).
///
// Spec §13 (Open): the test runner's "same value" check is not specified; strict equality
// (`===`) is used.
pub fn assert_equals(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let (e, a) = (arg(args, 0), arg(args, 1));
    if strict_eq(h.ctx(), &e, &a)? {
        return Ok(Value::Bool(true));
    }
    assert_failed(h, args.get(2), Some((e, a)))
}

/// `assertNear(expected, actual, delta[, message])` (v5).
pub fn assert_near(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let (e, a, d) = (arg(args, 0), arg(args, 1), arg(args, 2));
    if e.is_number() && a.is_number() && d.is_number() {
        let (Some(x), Some(y), Some(dl)) = (
            real_param(h, args, 0)?,
            real_param(h, args, 1)?,
            real_param(h, args, 2)?,
        ) else {
            return Ok(Value::Bool(false));
        };
        if (x - y).abs() <= dl {
            return Ok(Value::Bool(true));
        }
    }
    assert_failed(h, args.get(3), Some((e, a)))
}

/// `assertError(f[, message])` (v5): passes iff calling `f()` logs a system error. Outside a
/// test run errors raised by `f` are not caught.
pub fn assert_error(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    let f = arg(args, 0);
    if !matches!(f, Value::Function(_)) {
        let mut text = String::from("Assertion failed");
        if let Some(m) = args.get(1)
            && !m.is_null()
        {
            text.push_str(": ");
            text.push_str(&to_lstr(h, m)?.to_string_lossy());
        }
        text.push_str(" (expected a function)");
        log_console(h.ctx(), LogLevel::Error, text, None);
        return Ok(Value::Bool(false));
    }
    let before = h.ctx().log.system_errors();
    h.call(&f, &[])?;
    if h.ctx().log.system_errors() > before {
        return Ok(Value::Bool(true));
    }
    assert_failed(h, args.get(1), None)
}

/// `fail([message])` (v5).
pub fn fail(h: &mut dyn Host, args: &[Value]) -> Result<Value, RuntimeError> {
    assert_failed(h, args.first(), None)
}
