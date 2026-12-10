//! What compiled code needs to work on values in place: the layout of the runtime's data
//! (measured once, [`layout`]), the context a body receives ([`NativeCtx`]) and the inline
//! cache of a field read ([`FieldCache`]).
//!
//! [`leekscript_runtime::Value`] has a fixed layout (`repr(C, u8)`: tag byte, payload at 8).
//! The rest — where a reference count lives in an `Rc` allocation, where an instance keeps its
//! class and its field vector, where an array keeps its element vector, where a vector keeps
//! its buffer and length — belongs to the standard library and the runtime, so it is
//! **measured** on live values here instead of assumed, and checked: when anything is not as
//! compiled code expects (a word is not where it should be, two kinds of `Rc` disagree), there
//! is no layout and the code generator emits helper calls only. Ahead-of-time code bakes the
//! measured offsets in: they are part of the helper fingerprint a plugin is checked against
//! ([`crate::aot::helper_fingerprint`]).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;

use leekscript_runtime::value::FieldDecl;
use leekscript_runtime::{Array, ClassDef, Instance, LStr, Map, Object, Ram, Value};
use leekscript_vm::MemberCache;

/// Offsets (bytes) of the runtime's data, as measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct RtLayout {
    /// From the start of an `Rc` allocation (the pointer an `Rc` holds) to its value.
    pub(crate) rc_value: i32,
    /// From the start of an `Rc` allocation to its strong count.
    pub(crate) rc_strong: i32,
    /// From the payload of a [`Value::Str`] to the pointer of its `Rc` allocation.
    pub(crate) str_rc: i32,
    /// From an [`Instance`] to its class (`Rc<ClassDef>`).
    pub(crate) inst_class: i32,
    /// From an [`Instance`] to its field vector.
    pub(crate) inst_fields: i32,
    /// From an [`Array`] to its element vector.
    pub(crate) array_items: i32,
    /// From a [`ClassDef`] to its static field vector.
    pub(crate) class_statics: i32,
    /// From a `Vec<Value>` to its buffer pointer.
    pub(crate) vec_ptr: i32,
    /// From a `Vec<Value>` to its length.
    pub(crate) vec_len: i32,
    /// Whether a statement position `(file, line)` (`(u32, u32)`) keeps the file in its
    /// low half (as a little-endian `u64`; else the line).
    pub(crate) pos_file_low: bool,
}

/// Size of a [`Value`].
pub(crate) const VALUE_SIZE: i64 = 24;
/// Offset of a [`Value`]'s payload.
pub(crate) const PAYLOAD: i32 = 8;

/// The measured layout, or `None` when it is not what compiled code works with.
pub(crate) fn layout() -> Option<&'static RtLayout> {
    static LAYOUT: OnceLock<Option<RtLayout>> = OnceLock::new();
    LAYOUT.get_or_init(measure).as_ref()
}

/// The word at `addr`.
#[allow(unsafe_code)]
fn word(addr: usize) -> usize {
    // SAFETY: only called by `measure` on addresses inside live values it owns (the payload
    // of a `Value`, the start of an `Rc` allocation, a field of an `Instance` / `Array`, a
    // `Vec`), each at least one aligned word long, checked against what safe code reports.
    unsafe { std::ptr::read(addr as *const usize) }
}

/// The byte at `addr`.
#[allow(unsafe_code)]
fn byte(addr: usize) -> u8 {
    // SAFETY: only called by `measure` on the tag of a live `Value` it owns or on the first
    // byte of a `bool` payload (both initialised bytes).
    unsafe { std::ptr::read(addr as *const u8) }
}

/// The payload word `i` (0 or 1) of `v`.
fn payload(v: &Value, i: usize) -> usize {
    std::ptr::from_ref(v) as usize + PAYLOAD as usize + 8 * i
}

/// Measures the layout on live values and checks it.
fn measure() -> Option<RtLayout> {
    if std::mem::size_of::<Value>() != VALUE_SIZE as usize
        || std::mem::size_of::<usize>() != 8
        || std::mem::align_of::<Value>() != 8
    {
        return None;
    }
    // The tag (the payload's offset is fixed by `repr(C, u8)`).
    let tag = |v: &Value| byte(std::ptr::from_ref(v) as usize);
    let ram = Ram::unlimited();
    let class = Rc::new(ClassDef::user(
        "Probe",
        None,
        vec![FieldDecl {
            name: Rc::from("a"),
            visibility: leekscript_runtime::Visibility::Public,
            is_final: false,
        }],
    ));
    *class.statics.borrow_mut() = vec![Value::Int(9)];
    let inst = Instance::new(&ram, class.clone(), vec![Value::Int(7), Value::Real(2.5)]).ok()?;
    let array = Array::from_vec(&ram, vec![Value::Int(1), Value::Null, Value::Bool(true)]).ok()?;
    array.push(Value::Int(4)).ok()?;
    let samples = [
        Value::Instance(inst.clone()),
        Value::Array(array.clone()),
        Value::Class(class.clone()),
        Value::Map(Map::new(&ram).ok()?),
        Value::Object(Object::new(&ram).ok()?),
    ];
    // Tags of a few kinds.
    let tags_ok = tag(&Value::Null) == Value::TAG_NULL
        && tag(&Value::Bool(true)) == Value::TAG_BOOL
        && tag(&Value::Int(-1)) == Value::TAG_INT
        && tag(&Value::Real(1.0)) == Value::TAG_REAL
        && tag(&samples[0]) == Value::TAG_INSTANCE
        && tag(&samples[1]) == Value::TAG_ARRAY
        && word(payload(&Value::Int(-5), 0)) as i64 == -5
        && word(payload(&Value::Real(2.5), 0)) as u64 == 2.5f64.to_bits()
        && byte(payload(&Value::Bool(true), 0)) == 1;
    if !tags_ok {
        return None;
    }
    // Thin `Rc`s: the payload is the allocation, the value and the strong count at fixed
    // offsets from it.
    let rc_value = {
        let alloc = word(payload(&samples[0], 0));
        (Rc::as_ptr(&inst) as usize).wrapping_sub(alloc) as i32
    };
    let rc_strong = 0;
    let strong_at = |alloc: usize, expect: usize| word(alloc + rc_strong as usize) == expect;
    for (v, value_addr, count) in [
        (
            &samples[0],
            Rc::as_ptr(&inst) as usize,
            Rc::strong_count(&inst),
        ),
        (
            &samples[1],
            Rc::as_ptr(&array) as usize,
            Rc::strong_count(&array),
        ),
        (
            &samples[2],
            Rc::as_ptr(&class) as usize,
            Rc::strong_count(&class),
        ),
    ] {
        let alloc = word(payload(v, 0));
        if value_addr.wrapping_sub(alloc) as i32 != rc_value || !strong_at(alloc, count) {
            return None;
        }
        let extra = v.clone();
        let ok = strong_at(alloc, count + 1);
        drop(extra);
        if !ok || !strong_at(alloc, count) {
            return None;
        }
    }
    for v in &samples[3..] {
        let alloc = word(payload(v, 0));
        let extra = v.clone();
        let ok = strong_at(alloc, 2);
        drop(extra);
        if !ok || !strong_at(alloc, 1) {
            return None;
        }
    }
    // Strings: a fat `Rc<[u16]>`, the allocation pointer in one of the two payload words.
    let s = Value::Str(LStr::from("probe"));
    let str_rc = [0i32, 8].into_iter().find(|&o| {
        let alloc = word(payload(&s, o as usize / 8));
        if !alloc.is_multiple_of(8) || alloc < 4096 || word(alloc) != 1 {
            return false;
        }
        let extra = s.clone();
        let ok = word(alloc) == 2;
        drop(extra);
        ok && word(alloc) == 1
    })?;
    // Instances: class and field vector.
    let inst_addr = Rc::as_ptr(&inst) as usize;
    let inst_class = (std::ptr::from_ref(&inst.class) as usize).wrapping_sub(inst_addr) as i32;
    let inst_fields = (inst.fields_ptr() as usize).wrapping_sub(inst_addr) as i32;
    if word(inst_addr + inst_class as usize)
        != (Rc::as_ptr(&class) as usize).wrapping_sub(rc_value as usize)
    {
        return None;
    }
    // Arrays: element vector.
    let array_addr = Rc::as_ptr(&array) as usize;
    let array_items = (array.items_ptr() as usize).wrapping_sub(array_addr) as i32;
    // Vectors: buffer and length (told apart from the capacity: 4 elements after a push on 3).
    let (vec_ptr, vec_len) = {
        let v = array.items_ptr() as usize;
        let len = array.len();
        let ptr_off = (0..3).find(|&i| {
            let w = word(v + 8 * i);
            // The buffer holds the elements: the first one is `Int(1)`.
            w.is_multiple_of(8) && w >= 4096 && byte(w) == Value::TAG_INT && word(w + 8) == 1
        })?;
        let lens: Vec<usize> = (0..3)
            .filter(|&i| i != ptr_off && word(v + 8 * i) == len)
            .collect();
        let [len_off] = lens[..] else {
            return None;
        };
        (8 * ptr_off as i32, 8 * len_off as i32)
    };
    let fields_vec = inst.fields_ptr() as usize;
    let fields_buf = word(fields_vec + vec_ptr as usize);
    // Classes: static field vector.
    let class_statics =
        (class.statics.as_ptr() as usize).wrapping_sub(Rc::as_ptr(&class) as usize) as i32;
    let statics_buf = word(class.statics.as_ptr() as usize + vec_ptr as usize);
    let statics_ok = byte(statics_buf) == Value::TAG_INT && word(statics_buf + 8) == 9;
    let fields_ok = statics_ok
        && word(fields_vec + vec_len as usize) == 2
        && byte(fields_buf) == Value::TAG_INT
        && word(fields_buf + 8) == 7
        && word(fields_buf + VALUE_SIZE as usize + 8) as u64 == 2.5f64.to_bits();
    if !fields_ok || array.len() != 4 {
        return None;
    }
    // Statement positions: a `Vec<(u32, u32)>` laid out like the other vectors.
    let mut positions: Vec<(u32, u32)> = Vec::with_capacity(5);
    positions.push((7, 9));
    positions.push((1, 2));
    let pv = std::ptr::from_ref(&positions) as usize;
    let pbuf = word(pv + vec_ptr as usize);
    if pbuf != positions.as_ptr() as usize || word(pv + vec_len as usize) != 2 {
        return None;
    }
    let first = word(pbuf) as u64;
    let pos_file_low = if first == 7 | (9 << 32) {
        true
    } else if first == 9 | (7 << 32) {
        false
    } else {
        return None;
    };
    drop(positions);
    Some(RtLayout {
        rc_value,
        rc_strong,
        str_rc,
        inst_class,
        inst_fields,
        array_items,
        class_statics,
        vec_ptr,
        vec_len,
        pos_file_low,
    })
}

/// The context of a running compiled body (its fourth argument): the address of its value
/// temporaries, of `this`, the reading class (`-1` for none) and the address of the globals.
#[repr(C)]
#[derive(Debug)]
pub struct NativeCtx {
    /// [`leekscript_vm::Body::temps_ptr`].
    pub temps: *mut Value,
    /// [`leekscript_vm::Body::this_ptr`].
    pub this: *const Value,
    /// [`leekscript_vm::Body::class`], `-1` for none.
    pub class: i64,
    /// [`leekscript_vm::Body::globals_ptr`].
    pub globals: *const Value,
    /// [`leekscript_vm::Body::classes_ptr`].
    pub classes: *const Rc<ClassDef>,
    /// [`leekscript_vm::Body::lines_ptr`].
    pub lines: *mut Vec<(u32, u32)>,
    /// The body's returned value ([`leekscript_vm::BODY_RET_OFFSET`]).
    pub ret: *mut Value,
}

impl NativeCtx {
    /// The context of `body` (after its temporaries were reserved).
    #[inline]
    pub fn of(body: &mut leekscript_vm::Body<'_, '_, '_>) -> NativeCtx {
        NativeCtx {
            temps: body.temps_ptr(),
            this: body.this_ptr(),
            class: body.class().map_or(-1, |c| c as i64),
            globals: body.globals_ptr(),
            classes: body.classes_ptr(),
            lines: body.lines_ptr(),
            ret: std::ptr::from_mut(body)
                .cast::<u8>()
                .wrapping_add(leekscript_vm::BODY_RET_OFFSET)
                .cast::<Value>(),
        }
    }
}

/// Offsets of [`NativeCtx`]'s fields.
pub(crate) const CTX_TEMPS: i32 = 0;
pub(crate) const CTX_THIS: i32 = 8;
pub(crate) const CTX_CLASS: i32 = 16;
pub(crate) const CTX_GLOBALS: i32 = 24;
pub(crate) const CTX_CLASSES: i32 = 32;
pub(crate) const CTX_LINES: i32 = 40;
pub(crate) const CTX_RET: i32 = 48;

/// The inline cache of a field read (`o.name`, or `name` alone for a field of `this`): the
/// class of the last instance read (the word its `Rc` holds, kept alive by `keep` so that the
/// address cannot be reused by another class), the reading class and the field's layout
/// index. Compiled code reads the first three words; the helpers fill them on a miss.
#[repr(C)]
#[derive(Debug)]
pub struct FieldCache {
    class: Cell<usize>,
    from: Cell<i64>,
    index: Cell<usize>,
    /// For a field write, the tag of the values stored without conversion (`0xFF`: any).
    accept: Cell<i64>,
    keep: RefCell<Option<Rc<ClassDef>>>,
    /// The interpreter's cache of the member read (used by its slow path).
    pub(crate) vm: MemberCache,
}

/// Offsets of [`FieldCache`]'s words.
pub(crate) const CACHE_CLASS: i32 = 0;
pub(crate) const CACHE_FROM: i32 = 8;
pub(crate) const CACHE_INDEX: i32 = 16;
pub(crate) const CACHE_ACCEPT: i32 = 24;

impl Default for FieldCache {
    fn default() -> Self {
        FieldCache::new()
    }
}

impl FieldCache {
    /// An empty cache (matches no instance).
    pub fn new() -> FieldCache {
        FieldCache {
            class: Cell::new(0),
            from: Cell::new(-1),
            index: Cell::new(0),
            accept: Cell::new(-1),
            keep: RefCell::new(None),
            vm: MemberCache::new(None),
        }
    }

    /// Records a static field read from `from` that finds it: static `index` of class
    /// `class` (stored plus one: an empty cache matches nothing).
    pub(crate) fn fill_static(&self, class: usize, from: i64, index: usize) {
        self.class.set(class + 1);
        self.from.set(from);
        self.index.set(index);
    }

    /// Records a plain field write: instances of `class` written from `from` store into the
    /// field at `index`, values of tag `accept` (`0xFF`: any) without conversion.
    pub(crate) fn fill_write(&self, class: Rc<ClassDef>, from: i64, index: usize, accept: u8) {
        self.accept.set(i64::from(accept));
        self.fill(class, from, index);
    }

    /// Records a hit: instances of `class` read from `from` find the field at `index`.
    pub(crate) fn fill(&self, class: Rc<ClassDef>, from: i64, index: usize) {
        let Some(l) = layout() else {
            return;
        };
        let word = (Rc::as_ptr(&class) as usize).wrapping_sub(l.rc_value as usize);
        self.class.set(word);
        self.from.set(from);
        self.index.set(index);
        // The previous class is released after the new one is held.
        drop(self.keep.replace(Some(class)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_measured() {
        let l = layout().expect("the runtime layout is measured on this target");
        assert_eq!(l.rc_strong, 0);
        assert!(l.rc_value > 0 && l.rc_value % 8 == 0);
        assert!(l.str_rc == 0 || l.str_rc == 8);
        assert_ne!(l.vec_ptr, l.vec_len);
    }
}
