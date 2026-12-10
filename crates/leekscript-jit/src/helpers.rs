//! The runtime helpers compiled code calls: thin `extern "C"` shims over the operations of a
//! [`Body`] (and three pure math functions).
//!
//! Conventions: the first argument of a shim is the `*mut Body` the compiled function was
//! given; IR nodes are passed as addresses into the program the compiled code runs for (kept
//! alive by [`crate::JitProgram`], or by the plugin backend of `leekscript-aot`, which reaches
//! these same shims through the table of [`crate::aot`]); temporaries are `i64` indices
//! ([`NO_TEMP`] for none); booleans cross the boundary as `i32`. A fallible shim returns `0` on success and
//! `1` after recording the error in the body (shims answering a question return `0`/`1` and
//! `2` for an error).

use leekscript_runtime::{RuntimeError, operators};
use leekscript_vm::ir::{Callee, Conv, Expr, Place, Stmt};
use leekscript_vm::{Body, NO_TEMP, Operand, Step, TAG_BOOL, TAG_INT, TAG_REAL};

use crate::native::{self, FieldCache};

/// Runs `f` on the body behind `p`.
#[allow(unsafe_code)]
fn with_body<R>(p: *mut u8, f: impl FnOnce(&mut Body<'_, '_, '_>) -> R) -> R {
    // SAFETY: `p` is the `&mut Body` that the backend's `run` (`JitProgram`, or the plugin
    // backend of `leekscript-aot`, which follows the same contract) lent to the compiled
    // function for the duration of the call; the compiled code passes it unchanged to the
    // helpers and never touches it otherwise, and helpers do not nest (no helper calls another
    // through this pointer), so this is the only live reference while `f` runs. The closure is
    // generic over the body's lifetimes, so the reference cannot escape.
    let body = unsafe { &mut *p.cast::<Body<'_, '_, '_>>() };
    f(body)
}

/// The IR node at address `p`.
#[allow(unsafe_code)]
fn node<'a, T>(p: i64) -> &'a T {
    // SAFETY: `p` is the address of a node of the program the code runs for, of the type the
    // helper expects (`H::node` gives the kind of each helper's node argument): baked in as a
    // constant by the JIT, whose `JitProgram` owns an `Rc` of that (immutable) program for as
    // long as its code can run; or read from the table the plugin loader of `leekscript-aot`
    // built from the program it decoded (`aot::NodeTable`, same kind and ordinal as at
    // compile time), which its backend owns an `Rc` of. The reference is only used during the
    // helper call.
    unsafe { &*(p as usize as *const T) }
}

fn temp(t: i64) -> u32 {
    if t < 0 { NO_TEMP } else { t as u32 }
}

fn status(b: &mut Body<'_, '_, '_>, r: Result<(), RuntimeError>) -> i32 {
    match r {
        Ok(()) => 0,
        Err(e) => {
            b.set_error(e);
            1
        }
    }
}

fn answer(b: &mut Body<'_, '_, '_>, r: Result<bool, RuntimeError>) -> i32 {
    match r {
        Ok(x) => i32::from(x),
        Err(e) => {
            b.set_error(e);
            2
        }
    }
}

fn unpack_line(packed: i64) -> (u32, u32) {
    ((packed >> 32) as u32, packed as u32)
}

pub(crate) extern "C" fn h_line(b: *mut u8, packed: i64) {
    let (file, line) = unpack_line(packed);
    with_body(b, |b| b.line(file, line));
}

pub(crate) extern "C" fn h_get_line(b: *mut u8) -> i64 {
    with_body(b, |b| {
        let (file, line) = b.current_line();
        (i64::from(file) << 32) | i64::from(line)
    })
}

/// Records a native failure: `code` 0 is `TOO_MUCH_OPERATIONS`, 1 `DIVISION_BY_ZERO`; the
/// statement position is updated first unless `packed` is 0.
pub(crate) extern "C" fn h_fail(b: *mut u8, packed: i64, code: i64) {
    with_body(b, |b| {
        if packed != 0 {
            let (file, line) = unpack_line(packed);
            b.line(file, line);
        }
        b.set_error(if code == 0 {
            RuntimeError::too_much_operations()
        } else {
            RuntimeError::division_by_zero()
        });
    });
}

/// Writes `v` at index `i` of the out area `out` (32 bytes the compiled code passes).
#[allow(unsafe_code)]
fn write_out(out: i64, i: usize, v: i64) {
    // SAFETY: `out` is the address of the 32-byte, 8-aligned stack slot of the running
    // compiled function (`codegen::Gen::new`), live for the whole helper call; `i < 4`.
    unsafe { *(out as usize as *mut i64).add(i) = v };
}

/// Tag returned for an error.
const ERR: i32 = 5;

/// A value-producing operation (result in its destination temporary, which the compiled code
/// reads in place, or through [`h_peek`]): 0, or [`ERR`].
fn tagged(b: &mut Body<'_, '_, '_>, r: Result<(), RuntimeError>) -> i32 {
    match r {
        Ok(()) => 0,
        Err(e) => {
            b.set_error(e);
            ERR
        }
    }
}

/// The kind of the value in temporary `t` (`TAG_*`), its bits at `out[0]` (code generated
/// without the runtime layout reads results this way).
pub(crate) extern "C" fn h_peek(b: *mut u8, t: i64, out: i64) -> i32 {
    with_body(b, |b| {
        let (tag, bits) = b.peek(temp(t));
        write_out(out, 0, bits);
        tag
    })
}

pub(crate) extern "C" fn h_eval(b: *mut u8, e: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        let r = b.eval(node::<Expr>(e), temp(dst));
        tagged(b, r)
    })
}

/// 0 normal, 1 break, 2 continue, 3 return, 4 error.
pub(crate) extern "C" fn h_exec(b: *mut u8, s: i64) -> i32 {
    with_body(b, |b| match b.exec(node::<Stmt>(s)) {
        Ok(Step::Normal) => 0,
        Ok(Step::Break) => 1,
        Ok(Step::Continue) => 2,
        Ok(Step::Return) => 3,
        Err(e) => {
            b.set_error(e);
            4
        }
    })
}

pub(crate) extern "C" fn h_local(b: *mut u8, slot: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        b.local(slot as usize, temp(dst));
        0
    })
}

pub(crate) extern "C" fn h_global(b: *mut u8, g: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        b.global(g as usize, temp(dst));
        0
    })
}

pub(crate) extern "C" fn h_load_slot(b: *mut u8, slot: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        b.load_slot(slot as usize, temp(dst));
        0
    })
}

/// Stores into a dynamic slot's temporary `st`: moves `t` there when `new_ref`, else drops
/// the slot's previous non-scalar value.
pub(crate) extern "C" fn h_store_slot(b: *mut u8, st: i64, t: i64, new_ref: i32) {
    with_body(b, |b| {
        if new_ref != 0 {
            b.mov(temp(t), temp(st));
        } else {
            b.drop_temp(temp(st));
        }
    });
}

pub(crate) extern "C" fn h_clone(b: *mut u8, src: i64, dst: i64) {
    with_body(b, |b| b.clone_temp(temp(src), temp(dst)));
}

pub(crate) extern "C" fn h_box_int(b: *mut u8, dst: i64, v: i64) {
    with_body(b, |b| b.box_int(temp(dst), v));
}

pub(crate) extern "C" fn h_box_real(b: *mut u8, dst: i64, v: f64) {
    with_body(b, |b| b.box_real(temp(dst), v));
}

pub(crate) extern "C" fn h_box_bool(b: *mut u8, dst: i64, v: i32) {
    with_body(b, |b| b.box_bool(temp(dst), v != 0));
}

/// Stores the scalar (or null) of tag `tag` and bits `bits` into `dst`.
pub(crate) extern "C" fn h_box_dyn(b: *mut u8, dst: i64, tag: i32, bits: i64) {
    with_body(b, |b| match tag {
        TAG_BOOL => b.box_bool(temp(dst), bits != 0),
        TAG_INT => b.box_int(temp(dst), bits),
        TAG_REAL => b.box_real(temp(dst), f64::from_bits(bits as u64)),
        _ => b.drop_temp(temp(dst)),
    });
}

pub(crate) extern "C" fn h_int_slot(b: *mut u8, slot: i64) -> i64 {
    with_body(b, |b| b.int_slot(slot as usize))
}

pub(crate) extern "C" fn h_real_slot(b: *mut u8, slot: i64) -> f64 {
    with_body(b, |b| b.real_slot(slot as usize))
}

pub(crate) extern "C" fn h_bool_slot(b: *mut u8, slot: i64) -> i32 {
    with_body(b, |b| i32::from(b.bool_slot(slot as usize)))
}

pub(crate) extern "C" fn h_truthy(b: *mut u8, t: i64) -> i32 {
    with_body(b, |b| i32::from(b.truthy(temp(t))))
}

pub(crate) extern "C" fn h_drop(b: *mut u8, t: i64) {
    with_body(b, |b| b.drop_temp(temp(t)));
}

pub(crate) extern "C" fn h_mov(b: *mut u8, src: i64, dst: i64) {
    with_body(b, |b| b.mov(temp(src), temp(dst)));
}

pub(crate) extern "C" fn h_ret(b: *mut u8, t: i64) {
    with_body(b, |b| b.ret(temp(t)));
}

pub(crate) extern "C" fn h_default(b: *mut u8, conv: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        let r = b.default_value(node::<Conv>(conv), temp(dst));
        tagged(b, r)
    })
}

pub(crate) extern "C" fn h_post1(b: *mut u8, e: i64, t: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        let r = b.post1(node::<Expr>(e), temp(t), temp(dst));
        tagged(b, r)
    })
}

pub(crate) extern "C" fn h_convert(b: *mut u8, conv: i64, t: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        let r = b.convert(temp(t), node::<Conv>(conv), temp(dst));
        tagged(b, r)
    })
}

pub(crate) extern "C" fn h_binary(b: *mut u8, e: i64, ta: i64, tb: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        let Expr::Binary(op, ..) = node::<Expr>(e) else {
            return ERR;
        };
        let r = b.binary(*op, temp(ta), temp(tb), temp(dst));
        tagged(b, r)
    })
}

pub(crate) extern "C" fn h_binary_bool(b: *mut u8, e: i64, ta: i64, tb: i64) -> i32 {
    with_body(b, |b| {
        let Expr::Binary(op, ..) = node::<Expr>(e) else {
            return 2;
        };
        let r = b.binary_bool(*op, temp(ta), temp(tb));
        answer(b, r)
    })
}

fn operand(code: i64, idx: i64) -> Operand {
    match code {
        1 => Operand::Borrow(temp(idx)),
        2 => Operand::This,
        _ => Operand::Temp(temp(idx)),
    }
}

/// The reading class of the running code as compiled code sees it (`NativeCtx::class`).
fn from_word(b: &Body<'_, '_, '_>) -> i64 {
    b.class().map_or(-1, |c| c as i64)
}

/// `o.name` (the slow path of a field read: anything but an instance whose class the cache
/// holds); fills the cache when the read found a field.
pub(crate) extern "C" fn h_member(
    b: *mut u8,
    e: i64,
    code: i64,
    idx: i64,
    dst: i64,
    cache: i64,
) -> i32 {
    with_body(b, |b| {
        let e = node::<Expr>(e);
        let cache = node::<FieldCache>(cache);
        let src = operand(code, idx);
        let slot = match e {
            Expr::Member(_, name, _) if native::layout().is_some() => b.field_slot(src, name, true),
            _ => None,
        };
        let r = b.member(e, src, temp(dst), &cache.vm);
        if r.is_ok()
            && let Some((class, k)) = slot
        {
            cache.fill(class, from_word(b), k);
        }
        tagged(b, r)
    })
}

/// `C.name`, a static field (the slow path of [`Expr::Static`]): evaluated by the
/// interpreter; fills the cache when the read finds the field.
pub(crate) extern "C" fn h_static(b: *mut u8, e: i64, dst: i64, cache: i64) -> i32 {
    with_body(b, |b| {
        let e = node::<Expr>(e);
        let cache = node::<FieldCache>(cache);
        let slot = match e {
            Expr::Static(c, name) if native::layout().is_some() => b.static_slot(*c, name),
            _ => None,
        };
        let r = b.eval(e, temp(dst));
        if r.is_ok()
            && let Some((dc, j)) = slot
        {
            cache.fill_static(dc, from_word(b), j);
        }
        tagged(b, r)
    })
}

/// `name` alone, a field of `this` (the slow path of [`Expr::ThisField`]): evaluated by the
/// interpreter; fills the cache when `this` is an instance with that field.
pub(crate) extern "C" fn h_this_field(b: *mut u8, e: i64, dst: i64, cache: i64) -> i32 {
    with_body(b, |b| {
        let e = node::<Expr>(e);
        let cache = node::<FieldCache>(cache);
        let slot = match e {
            Expr::ThisField(name) if native::layout().is_some() => {
                b.field_slot(Operand::This, name, false)
            }
            _ => None,
        };
        let r = b.eval(e, temp(dst));
        if r.is_ok()
            && let Some((class, k)) = slot
        {
            cache.fill(class, from_word(b), k);
        }
        tagged(b, r)
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) extern "C" fn h_index_of(
    b: *mut u8,
    e: i64,
    code: i64,
    idx: i64,
    tk: i64,
    has_int: i64,
    key: i64,
    dst: i64,
) -> i32 {
    with_body(b, |b| {
        let int_key = (has_int != 0).then_some(key);
        let r = b.index_of(
            node::<Expr>(e),
            operand(code, idx),
            temp(tk),
            int_key,
            temp(dst),
        );
        tagged(b, r)
    })
}

pub(crate) extern "C" fn h_array(b: *mut u8, t0: i64, n: i64, legacy: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        let r = b.array(temp(t0), n as u32, legacy != 0, temp(dst));
        status(b, r)
    })
}

pub(crate) extern "C" fn h_legacy_map(b: *mut u8, t0: i64, n: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        let r = b.legacy_map(temp(t0), n as u32, temp(dst));
        status(b, r)
    })
}

pub(crate) extern "C" fn h_map_new(b: *mut u8, dst: i64) -> i32 {
    with_body(b, |b| {
        let r = b.map_new(temp(dst));
        status(b, r)
    })
}

pub(crate) extern "C" fn h_map_insert(b: *mut u8, tm: i64, tk: i64, tv: i64) -> i32 {
    with_body(b, |b| {
        let r = b.map_insert(temp(tm), temp(tk), temp(tv));
        status(b, r)
    })
}

pub(crate) extern "C" fn h_object_new(b: *mut u8, dst: i64) -> i32 {
    with_body(b, |b| {
        let r = b.object_new(temp(dst));
        status(b, r)
    })
}

pub(crate) extern "C" fn h_object_set(b: *mut u8, name: i64, to: i64, tv: i64) -> i32 {
    with_body(b, |b| {
        let r = b.object_set(temp(to), node::<String>(name), temp(tv));
        status(b, r)
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) extern "C" fn h_call(
    b: *mut u8,
    callee: i64,
    pre: i64,
    pre2: i64,
    t0: i64,
    n: i64,
    dst: i64,
) -> i32 {
    with_body(b, |b| {
        let r = b.call(
            node::<Callee>(callee),
            temp(pre),
            temp(pre2),
            temp(t0),
            n as u32,
            temp(dst),
        );
        tagged(b, r)
    })
}

/// `f(…)` of a library function by name or namespace (`callee` a `Callee::System` or
/// `Callee::Namespace`).
pub(crate) extern "C" fn h_call_system(b: *mut u8, callee: i64, t0: i64, n: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        let r = match node::<Callee>(callee) {
            Callee::System(def) | Callee::Namespace(def) => {
                b.call_system(def, temp(t0), n as u32, temp(dst))
            }
            _ => Ok(()),
        };
        tagged(b, r)
    })
}

/// `f(…)` of a host function by name (`callee` a `Callee::Host`).
pub(crate) extern "C" fn h_call_host(b: *mut u8, callee: i64, t0: i64, n: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        let r = match node::<Callee>(callee) {
            Callee::Host(id) => b.call_host(*id, temp(t0), n as u32, temp(dst)),
            _ => Ok(()),
        };
        tagged(b, r)
    })
}

/// `f(…)` of a user function by name (`callee` a `Callee::User`).
pub(crate) extern "C" fn h_call_user(b: *mut u8, callee: i64, t0: i64, n: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        let r = match node::<Callee>(callee) {
            Callee::User(func) => b.call_user(*func, temp(t0), n as u32, temp(dst)),
            _ => Ok(()),
        };
        tagged(b, r)
    })
}

/// `m(…)` inside a class (`callee` a `Callee::ThisMethod`), with the call site's cache.
pub(crate) extern "C" fn h_call_this(
    b: *mut u8,
    callee: i64,
    t0: i64,
    n: i64,
    dst: i64,
    cache: i64,
) -> i32 {
    with_body(b, |b| {
        let site = &node::<FieldCache>(cache).vm;
        let r = match node::<Callee>(callee) {
            Callee::ThisMethod(c, name) => {
                b.call_this_method(*c, name, temp(t0), n as u32, temp(dst), site)
            }
            _ => Ok(()),
        };
        tagged(b, r)
    })
}

/// `o.m(…)` (`callee` a `Callee::Method`), the receiver in temporary `pre`, with the call
/// site's cache.
pub(crate) extern "C" fn h_call_method(
    b: *mut u8,
    callee: i64,
    pre: i64,
    t0: i64,
    n: i64,
    dst: i64,
    cache: i64,
) -> i32 {
    with_body(b, |b| {
        let site = &node::<FieldCache>(cache).vm;
        let r = b.call_method(
            node::<Callee>(callee),
            temp(pre),
            temp(t0),
            n as u32,
            temp(dst),
            site,
        );
        tagged(b, r)
    })
}

/// `o.name = v` (`p` a `Place::Member`, the object in temporary `to`) or `name = v` (a
/// `Place::ThisField`, `to` unused), the value in `tv`: fills the cache when the write is a
/// plain store into a field.
pub(crate) extern "C" fn h_write_field(
    b: *mut u8,
    p: i64,
    to: i64,
    tv: i64,
    dst: i64,
    cache: i64,
) -> i32 {
    with_body(b, |b| {
        let p = node::<Place>(p);
        let cache = node::<FieldCache>(cache);
        let slot = if native::layout().is_some() {
            b.field_write_slot(p, temp(to))
        } else {
            None
        };
        let r = match p {
            Place::Member(..) => b.write_obj(p, temp(to), NO_TEMP, temp(tv), temp(dst)),
            _ => b.write(p, temp(tv), temp(dst)),
        };
        if r.is_ok()
            && let Some((class, k, accept)) = slot
        {
            cache.fill_write(class, from_word(b), k, accept);
        }
        tagged(b, r)
    })
}

pub(crate) extern "C" fn h_write(b: *mut u8, p: i64, t: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        let r = b.write(node::<Place>(p), temp(t), temp(dst));
        tagged(b, r)
    })
}

pub(crate) extern "C" fn h_write_obj(
    b: *mut u8,
    p: i64,
    to: i64,
    tk: i64,
    tv: i64,
    dst: i64,
) -> i32 {
    with_body(b, |b| {
        let r = b.write_obj(node::<Place>(p), temp(to), temp(tk), temp(tv), temp(dst));
        tagged(b, r)
    })
}

fn compound_parts<'a>(e: i64) -> Option<(leekscript_vm::ir::AssignOp, &'a Place)> {
    match node::<Expr>(e) {
        Expr::Compound(op, p, _) => Some((*op, p)),
        _ => None,
    }
}

pub(crate) extern "C" fn h_compound_old(b: *mut u8, e: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        let Some((op, p)) = compound_parts(e) else {
            return ERR;
        };
        let r = b.compound_old(op, p, temp(dst));
        tagged(b, r)
    })
}

pub(crate) extern "C" fn h_compound_finish(
    b: *mut u8,
    e: i64,
    told: i64,
    tv: i64,
    dst: i64,
) -> i32 {
    with_body(b, |b| {
        let Some((op, p)) = compound_parts(e) else {
            return ERR;
        };
        let r = b.compound_finish(op, p, temp(told), temp(tv), temp(dst));
        tagged(b, r)
    })
}

pub(crate) extern "C" fn h_compound_obj(
    b: *mut u8,
    e: i64,
    to: i64,
    tk: i64,
    tv: i64,
    dst: i64,
) -> i32 {
    with_body(b, |b| {
        let Some((op, p)) = compound_parts(e) else {
            return ERR;
        };
        let r = b.compound_obj(op, p, temp(to), temp(tk), temp(tv), temp(dst));
        tagged(b, r)
    })
}

pub(crate) extern "C" fn h_compound_dyn(b: *mut u8, e: i64, told: i64, tv: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        let Some((op, _)) = compound_parts(e) else {
            return ERR;
        };
        let r = b.compound_value(op, temp(told), temp(tv), temp(dst));
        tagged(b, r)
    })
}

pub(crate) extern "C" fn h_incdec_obj(b: *mut u8, e: i64, to: i64, tk: i64, dst: i64) -> i32 {
    with_body(b, |b| {
        let r = b.incdec_obj(node::<Expr>(e), temp(to), temp(tk), temp(dst));
        tagged(b, r)
    })
}

/// `x++`… on a dynamic slot whose value is in temporary `st`: status; the expression's tag
/// and bits at `out[0..2]`, the slot's new tag and bits at `out[2..4]`.
pub(crate) extern "C" fn h_incdec_dyn(b: *mut u8, e: i64, st: i64, dst: i64, out: i64) -> i32 {
    with_body(b, |b| {
        let Expr::IncDec { inc, prefix, .. } = node::<Expr>(e) else {
            return 1;
        };
        match b.incdec_temp(temp(st), *inc, *prefix, temp(dst)) {
            Ok(()) => {
                let (rt, rb) = b.peek(temp(dst));
                let (nt, nb) = b.peek(temp(st));
                write_out(out, 0, i64::from(rt));
                write_out(out, 1, rb);
                write_out(out, 2, i64::from(nt));
                write_out(out, 3, nb);
                0
            }
            Err(err) => {
                b.set_error(err);
                1
            }
        }
    })
}

pub(crate) extern "C" fn h_decl(b: *mut u8, s: i64, t: i64) -> i32 {
    with_body(b, |b| {
        let r = b.decl(node::<Stmt>(s), temp(t));
        status(b, r)
    })
}

pub(crate) extern "C" fn h_global_begin(b: *mut u8, index: i64) -> i32 {
    with_body(b, |b| i32::from(b.global_begin(index as usize)))
}

pub(crate) extern "C" fn h_global_set(b: *mut u8, s: i64, t: i64) -> i32 {
    with_body(b, |b| {
        let r = b.global_set(node::<Stmt>(s), temp(t));
        status(b, r)
    })
}

pub(crate) extern "C" fn h_iter_start(b: *mut u8, s: i64, t: i64, it: i64) -> i32 {
    with_body(b, |b| {
        let r = b.iter_start(node::<Stmt>(s), temp(t), it as u32);
        answer(b, r)
    })
}

/// The next element of a walk: 0 at the end, 1 with the value's tag and bits at
/// `out[0..2]` and the key's at `out[2..4]`, 2 for an error.
pub(crate) extern "C" fn h_iter_next(b: *mut u8, it: i64, tk: i64, tv: i64, out: i64) -> i32 {
    with_body(b, |b| match b.iter_next(it as u32, temp(tk), temp(tv)) {
        Ok(true) => {
            let (vt, vb) = b.peek(temp(tv));
            let (kt, kb) = b.peek(temp(tk));
            write_out(out, 0, i64::from(vt));
            write_out(out, 1, vb);
            write_out(out, 2, i64::from(kt));
            write_out(out, 3, kb);
            1
        }
        Ok(false) => 0,
        Err(e) => {
            b.set_error(e);
            2
        }
    })
}

pub(crate) extern "C" fn h_iter_end(b: *mut u8, it: i64) {
    with_body(b, |b| b.iter_end(it as u32));
}

pub(crate) extern "C" fn h_long_pow(a: i64, b: i64) -> i64 {
    operators::long_pow(a, b)
}

pub(crate) extern "C" fn h_java_pow(a: f64, b: f64) -> f64 {
    operators::java_pow(a, b)
}

pub(crate) extern "C" fn h_fmod(a: f64, b: f64) -> f64 {
    a % b
}
