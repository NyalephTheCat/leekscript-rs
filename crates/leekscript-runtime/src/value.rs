//! The value model (semantics §2).
//!
//! Scalars (`null`, booleans, integers, reals, strings) are immutable. Big integers and
//! intervals are immutable but shared by reference. Arrays, maps, sets, anonymous objects and
//! class instances are mutable reference values (`Rc` + interior mutability): assignment,
//! argument passing and storing never copy them (semantics §2.10).
//!
//! Every container keeps a [`Ram`] handle and accounts its size (operations §5): growth goes
//! through checked allocations, the units are released when the container is dropped.

use std::any::Any;
use std::cell::{Cell, Ref, RefCell};
use std::fmt;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::rc::{Rc, Weak};

use indexmap::{IndexMap, IndexSet};
use num_bigint::BigInt;

use crate::budget::{
    Contents, RAM_ARRAY_BASE, RAM_INSTANCE_BASE, RAM_INSTANCE_FIELD, RAM_MAP_BASE, RAM_MAP_ENTRY,
    RAM_OBJECT_BASE, RAM_OBJECT_FIELD, RAM_SET_BASE, Ram,
};
use crate::error::{ErrorCode, RuntimeError};
use crate::lstr::LStr;

/// `typeOf` result for `null`.
pub const TYPE_NULL: i64 = 0;
/// `typeOf` result for integers, reals and big integers.
pub const TYPE_NUMBER: i64 = 1;
/// `typeOf` result for booleans.
pub const TYPE_BOOLEAN: i64 = 2;
/// `typeOf` result for strings.
pub const TYPE_STRING: i64 = 3;
/// `typeOf` result for arrays.
pub const TYPE_ARRAY: i64 = 4;
/// `typeOf` result for functions.
pub const TYPE_FUNCTION: i64 = 5;
/// `typeOf` result for classes.
pub const TYPE_CLASS: i64 = 6;
/// `typeOf` result for anonymous objects and class instances.
pub const TYPE_OBJECT: i64 = 7;
/// `typeOf` result for maps.
pub const TYPE_MAP: i64 = 8;
/// `typeOf` result for sets.
pub const TYPE_SET: i64 = 9;
/// `typeOf` result for intervals.
pub const TYPE_INTERVAL: i64 = 10;

/// A small, deterministic, non-cryptographic hasher (FxHash) used by maps and sets.
///
/// Hashes never influence iteration order (maps and sets are insertion-ordered).
#[derive(Default, Clone, Copy)]
pub struct FxHasher(u64);

impl Hasher for FxHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b as u64);
        }
    }
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    fn write_u8(&mut self, i: u8) {
        self.write_u64(i as u64);
    }
    fn write_u16(&mut self, i: u16) {
        self.write_u64(i as u64);
    }
    fn write_u32(&mut self, i: u32) {
        self.write_u64(i as u64);
    }
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
}

/// Hasher builder for [`FxHasher`].
pub type FxBuild = BuildHasherDefault<FxHasher>;

/// A LeekScript value.
///
/// The layout is fixed (`repr(C, u8)`): a one-byte tag — the variant's index in declaration
/// order, [`Value::TAG_NULL`] to [`Value::TAG_FUNCTION`] — then the variant's payload at offset
/// 8 (an `i64`, an `f64`, a `bool` or a reference-counted pointer). Compiled code
/// (`leekscript-jit`) reads and writes values in place through it.
#[derive(Default)]
#[repr(C, u8)]
pub enum Value {
    /// `null`.
    #[default]
    Null,
    /// A boolean.
    Bool(bool),
    /// A 64-bit integer (wrapping arithmetic).
    Int(i64),
    /// A 64-bit IEEE real.
    Real(f64),
    /// An arbitrary-precision integer (v4+).
    Big(Rc<BigValue>),
    /// An immutable UTF-16 string.
    Str(LStr),
    /// A dense array (v4+).
    Array(Rc<Array>),
    /// An insertion-ordered map (v4+).
    Map(Rc<Map>),
    /// A legacy array (v1–3): ordered hash with integer and string keys.
    Legacy(Rc<crate::legacy::LegacyArray>),
    /// An insertion-ordered set.
    Set(Rc<Set>),
    /// An integer or real interval.
    Interval(Rc<Interval>),
    /// An anonymous object (`{…}`, class `Object`).
    Object(Rc<Object>),
    /// An instance of a user class.
    Instance(Rc<Instance>),
    /// A class value (built-in or user).
    Class(Rc<ClassDef>),
    /// A function value (user function, lambda, system function, method).
    Function(Rc<Function>),
}

impl Clone for Value {
    /// Scalars are copied inline; values holding a reference go through an out-of-line
    /// function (most clones on the hot paths are of scalars).
    #[inline]
    fn clone(&self) -> Self {
        match self {
            Value::Null => Value::Null,
            Value::Bool(b) => Value::Bool(*b),
            Value::Int(i) => Value::Int(*i),
            Value::Real(r) => Value::Real(*r),
            _ => self.clone_ref(),
        }
    }
}

impl Value {
    /// Tag of [`Value::Null`] ([`Value`]'s layout).
    pub const TAG_NULL: u8 = 0;
    /// Tag of [`Value::Bool`].
    pub const TAG_BOOL: u8 = 1;
    /// Tag of [`Value::Int`].
    pub const TAG_INT: u8 = 2;
    /// Tag of [`Value::Real`].
    pub const TAG_REAL: u8 = 3;
    /// Tag of [`Value::Big`].
    pub const TAG_BIG: u8 = 4;
    /// Tag of [`Value::Str`].
    pub const TAG_STR: u8 = 5;
    /// Tag of [`Value::Array`].
    pub const TAG_ARRAY: u8 = 6;
    /// Tag of [`Value::Map`].
    pub const TAG_MAP: u8 = 7;
    /// Tag of [`Value::Legacy`].
    pub const TAG_LEGACY: u8 = 8;
    /// Tag of [`Value::Set`].
    pub const TAG_SET: u8 = 9;
    /// Tag of [`Value::Interval`].
    pub const TAG_INTERVAL: u8 = 10;
    /// Tag of [`Value::Object`].
    pub const TAG_OBJECT: u8 = 11;
    /// Tag of [`Value::Instance`].
    pub const TAG_INSTANCE: u8 = 12;
    /// Tag of [`Value::Class`].
    pub const TAG_CLASS: u8 = 13;
    /// Tag of [`Value::Function`].
    pub const TAG_FUNCTION: u8 = 14;

    /// The tag of this value in its layout.
    pub fn tag(&self) -> u8 {
        match self {
            Value::Null => Value::TAG_NULL,
            Value::Bool(_) => Value::TAG_BOOL,
            Value::Int(_) => Value::TAG_INT,
            Value::Real(_) => Value::TAG_REAL,
            Value::Big(_) => Value::TAG_BIG,
            Value::Str(_) => Value::TAG_STR,
            Value::Array(_) => Value::TAG_ARRAY,
            Value::Map(_) => Value::TAG_MAP,
            Value::Legacy(_) => Value::TAG_LEGACY,
            Value::Set(_) => Value::TAG_SET,
            Value::Interval(_) => Value::TAG_INTERVAL,
            Value::Object(_) => Value::TAG_OBJECT,
            Value::Instance(_) => Value::TAG_INSTANCE,
            Value::Class(_) => Value::TAG_CLASS,
            Value::Function(_) => Value::TAG_FUNCTION,
        }
    }

    /// [`Clone::clone`] of any value (the reference counted ones).
    #[inline(never)]
    fn clone_ref(&self) -> Value {
        match self {
            Value::Null => Value::Null,
            Value::Bool(b) => Value::Bool(*b),
            Value::Int(i) => Value::Int(*i),
            Value::Real(r) => Value::Real(*r),
            Value::Big(b) => Value::Big(b.clone()),
            Value::Str(s) => Value::Str(s.clone()),
            Value::Array(a) => Value::Array(a.clone()),
            Value::Map(m) => Value::Map(m.clone()),
            Value::Legacy(a) => Value::Legacy(a.clone()),
            Value::Set(s) => Value::Set(s.clone()),
            Value::Interval(i) => Value::Interval(i.clone()),
            Value::Object(o) => Value::Object(o.clone()),
            Value::Instance(i) => Value::Instance(i.clone()),
            Value::Class(c) => Value::Class(c.clone()),
            Value::Function(f) => Value::Function(f.clone()),
        }
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => write!(f, "null"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Real(r) => write!(f, "{}", crate::numfmt::real_to_string(*r)),
            Value::Big(b) => write!(f, "{}L", b.value),
            Value::Str(s) => write!(f, "{s:?}"),
            Value::Array(a) => write!(f, "<array len={}>", a.len()),
            Value::Map(m) => write!(f, "<map len={}>", m.len()),
            Value::Legacy(a) => write!(f, "<legacy array len={}>", a.len()),
            Value::Set(s) => write!(f, "<set len={}>", s.len()),
            Value::Interval(i) => write!(f, "<interval {:?}>", i),
            Value::Object(o) => write!(f, "<object fields={}>", o.len()),
            Value::Instance(i) => write!(f, "<instance {}>", i.class.name),
            Value::Class(c) => write!(f, "<class {}>", c.name),
            Value::Function(func) => write!(f, "{}", func.display_name()),
        }
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Bool(b)
    }
}
impl From<i64> for Value {
    fn from(i: i64) -> Self {
        Value::Int(i)
    }
}
impl From<f64> for Value {
    fn from(r: f64) -> Self {
        Value::Real(r)
    }
}
impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::Str(LStr::from(s))
    }
}
impl From<LStr> for Value {
    fn from(s: LStr) -> Self {
        Value::Str(s)
    }
}

impl Value {
    /// `typeOf(v)` (semantics §2.11.4).
    pub fn type_id(&self) -> i64 {
        match self {
            Value::Null => TYPE_NULL,
            Value::Bool(_) => TYPE_BOOLEAN,
            Value::Int(_) | Value::Real(_) | Value::Big(_) => TYPE_NUMBER,
            Value::Str(_) => TYPE_STRING,
            Value::Array(_) | Value::Legacy(_) => TYPE_ARRAY,
            Value::Function(_) => TYPE_FUNCTION,
            Value::Class(_) => TYPE_CLASS,
            Value::Object(_) | Value::Instance(_) => TYPE_OBJECT,
            Value::Map(_) => TYPE_MAP,
            Value::Set(_) => TYPE_SET,
            Value::Interval(_) => TYPE_INTERVAL,
        }
    }

    /// LeekScript type name used in error parameters (semantics §8.4).
    pub fn type_name(&self) -> String {
        match self {
            Value::Null => "null".into(),
            Value::Bool(_) => "boolean".into(),
            Value::Int(_) => "integer".into(),
            Value::Real(_) => "real".into(),
            Value::Big(_) => "big_integer".into(),
            Value::Str(_) => "string".into(),
            Value::Array(_) | Value::Legacy(_) => "Array".into(),
            Value::Map(_) => "Map".into(),
            Value::Set(_) => "Set".into(),
            Value::Interval(i) => match i.bounds {
                Bounds::Int(..) => "Interval<integer>".into(),
                Bounds::Real(..) => "Interval<real>".into(),
            },
            Value::Object(_) => "Object".into(),
            Value::Instance(i) => i.class.name.to_string(),
            Value::Class(_) => "Class".into(),
            Value::Function(_) => "Function".into(),
        }
    }

    /// Whether the value is `null`.
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Whether the value is an integer, a real or a big integer.
    pub fn is_number(&self) -> bool {
        matches!(self, Value::Int(_) | Value::Real(_) | Value::Big(_))
    }

    /// Whether the value is a mutable container or object (participates in the printing
    /// "visited" set, semantics §5.3).
    pub fn is_container(&self) -> bool {
        matches!(
            self,
            Value::Array(_)
                | Value::Map(_)
                | Value::Set(_)
                | Value::Object(_)
                | Value::Instance(_)
                | Value::Legacy(_)
        )
    }

    /// Identity address of a reference value (containers, objects, intervals, classes,
    /// functions, big integers), `None` for scalars.
    pub fn identity(&self) -> Option<usize> {
        match self {
            Value::Array(a) => Some(Rc::as_ptr(a) as *const u8 as usize),
            Value::Map(m) => Some(Rc::as_ptr(m) as *const u8 as usize),
            Value::Legacy(a) => Some(Rc::as_ptr(a) as *const u8 as usize),
            Value::Set(s) => Some(Rc::as_ptr(s) as *const u8 as usize),
            Value::Object(o) => Some(Rc::as_ptr(o) as *const u8 as usize),
            Value::Instance(i) => Some(Rc::as_ptr(i) as *const u8 as usize),
            Value::Interval(i) => Some(Rc::as_ptr(i) as *const u8 as usize),
            Value::Class(c) => Some(Rc::as_ptr(c) as *const u8 as usize),
            Value::Function(f) => Some(Rc::as_ptr(f) as *const u8 as usize),
            Value::Big(b) => Some(Rc::as_ptr(b) as *const u8 as usize),
            _ => None,
        }
    }

    /// Reference identity (`same object`) for reference values; `false` for scalars.
    pub fn same_ref(&self, other: &Value) -> bool {
        match (self.identity(), other.identity()) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    }

    /// Java `equals` ("native" equality, stdlib §1.8): used by map keys, set elements and
    /// several library functions. `1 ≠ 1.0`, `NaN = NaN`, `0.0 ≠ -0.0`, big ≠ integer, reference
    /// values by identity (bound methods: same receiver and name).
    pub fn native_eq(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Real(a), Value::Real(b)) => canonical_bits(*a) == canonical_bits(*b),
            (Value::Big(a), Value::Big(b)) => a.value == b.value,
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::Function(a), Value::Function(b)) => a.same(b),
            _ => self.same_ref(other),
        }
    }

    /// A new big-integer value (RAM accounted, `⌊bitLength / 64⌋` units).
    pub fn big(ram: &Ram, value: BigInt) -> Result<Value, RuntimeError> {
        Ok(Value::Big(Rc::new(BigValue::new(ram, value)?)))
    }
}

/// `Double.doubleToLongBits`: raw bits with NaN canonicalised.
pub fn canonical_bits(x: f64) -> u64 {
    if x.is_nan() {
        0x7ff8_0000_0000_0000
    } else {
        x.to_bits()
    }
}

/// Map key / set element wrapper with Java ("native") equality and a consistent hash.
#[derive(Clone, Debug)]
pub struct Key(pub Value);

impl PartialEq for Key {
    fn eq(&self, other: &Key) -> bool {
        self.0.native_eq(&other.0)
    }
}
impl Eq for Key {}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match &self.0 {
            Value::Null => state.write_u8(0),
            Value::Bool(b) => state.write_u8(1 + *b as u8),
            Value::Int(i) => {
                state.write_u8(3);
                state.write_u64(*i as u64);
            }
            Value::Real(r) => {
                state.write_u8(4);
                state.write_u64(canonical_bits(*r));
            }
            Value::Big(b) => {
                state.write_u8(5);
                b.value.hash(state);
            }
            Value::Str(s) => {
                state.write_u8(6);
                s.hash(state);
            }
            Value::Function(f) => {
                state.write_u8(7);
                match &f.receiver {
                    Some(r) => {
                        Key(r.clone()).hash(state);
                        f.name.to_string().hash(state);
                    }
                    None => state.write_usize(Rc::as_ptr(f) as *const u8 as usize),
                }
            }
            other => {
                state.write_u8(8);
                state.write_usize(other.identity().unwrap_or(0));
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Big integers

/// An immutable big integer with its RAM accounting.
pub struct BigValue {
    /// The value.
    pub value: BigInt,
    units: i64,
    ram: Ram,
    /// The cropped text of a very large value, computed (and billed) on its first rendering.
    cropped: std::cell::OnceCell<String>,
}

impl BigValue {
    /// Wraps a big integer, allocating `⌊bitLength / 64⌋` RAM units.
    pub fn new(ram: &Ram, value: BigInt) -> Result<BigValue, RuntimeError> {
        let units = (value.bits() / 64) as i64;
        let b = BigValue {
            value,
            units,
            ram: ram.clone(),
            cropped: std::cell::OnceCell::new(),
        };
        ram.alloc(units)?;
        Ok(b)
    }
}

impl BigValue {
    /// The cropped text, if already computed.
    pub fn cropped(&self) -> Option<&str> {
        self.cropped.get().map(String::as_str)
    }

    /// Keeps the cropped text (the value is immutable).
    pub fn set_cropped(&self, s: String) -> &str {
        self.cropped.get_or_init(|| s)
    }
}

// ---------------------------------------------------------------------------------------------
// Release of deep value graphs

thread_local! {
    /// Containers waiting to be dropped by the outermost container drop.
    static RELEASED: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
    /// Whether a container drop is draining [`RELEASED`].
    static DRAINING: Cell<bool> = const { Cell::new(false) };
}

/// Whether dropping `v` frees a container (and so may drop more values).
fn last_container(v: &Value) -> bool {
    match v {
        Value::Array(r) => Rc::strong_count(r) == 1,
        Value::Map(r) => Rc::strong_count(r) == 1,
        Value::Legacy(r) => Rc::strong_count(r) == 1,
        Value::Set(r) => Rc::strong_count(r) == 1,
        Value::Object(r) => Rc::strong_count(r) == 1,
        Value::Instance(r) => Rc::strong_count(r) == 1,
        _ => false,
    }
}

/// Drops the values of a container being dropped without recursing: the containers they
/// free are queued and dropped one by one by the outermost container drop, so a linked
/// list of a million instances does not overflow the stack.
pub(crate) fn release(values: impl Iterator<Item = Value>) {
    let mut owned = Vec::new();
    for v in values {
        if last_container(&v) {
            owned.push(v);
        }
    }
    if owned.is_empty() {
        return;
    }
    RELEASED.with(|q| q.borrow_mut().append(&mut owned));
    if DRAINING.with(|d| d.replace(true)) {
        return;
    }
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            DRAINING.with(|d| d.set(false));
        }
    }
    let _done = Done;
    while let Some(v) = RELEASED.with(|q| q.borrow_mut().pop()) {
        drop(v);
    }
}

impl Drop for BigValue {
    fn drop(&mut self) {
        self.ram.free(self.units);
    }
}

// ---------------------------------------------------------------------------------------------
// Arrays

/// A dense, 0-based, mutable array (v4+). RAM: 11 + 1 per element.
pub struct Array {
    items: RefCell<Vec<Value>>,
    units: Cell<i64>,
    ram: Ram,
    /// Slot in the RAM handle's registry of live containers.
    slot: u32,
}

impl Array {
    /// A new empty array.
    pub fn new(ram: &Ram) -> Result<Rc<Array>, RuntimeError> {
        Array::from_vec(ram, Vec::new())
    }

    /// A new array holding `items` (RAM 11 + len).
    pub fn from_vec(ram: &Ram, items: Vec<Value>) -> Result<Rc<Array>, RuntimeError> {
        let units = RAM_ARRAY_BASE + items.len() as i64;
        ram.next_object_id();
        let a = Rc::new_cyclic(|me: &Weak<Array>| Array {
            items: RefCell::new(items),
            units: Cell::new(units),
            ram: ram.clone(),
            slot: ram.register(me.clone()),
        });
        ram.alloc(units)?;
        Ok(a)
    }

    /// The RAM handle the array accounts into.
    pub fn ram(&self) -> &Ram {
        &self.ram
    }

    fn grow(&self, n: i64) -> Result<(), RuntimeError> {
        self.units.set(self.units.get() + n);
        self.ram.alloc(n)
    }

    fn shrink(&self, n: i64) {
        self.units.set(self.units.get() - n);
        self.ram.free(n);
    }

    /// Re-synchronises the RAM units with the current size (bulk operations).
    fn resync(&self) -> Result<(), RuntimeError> {
        let want = RAM_ARRAY_BASE + self.len() as i64;
        let diff = want - self.units.get();
        if diff > 0 {
            self.grow(diff)
        } else {
            self.shrink(-diff);
            Ok(())
        }
    }

    /// Number of elements.
    pub fn len(&self) -> usize {
        self.items.borrow().len()
    }

    /// Whether the array is empty.
    pub fn is_empty(&self) -> bool {
        self.items.borrow().is_empty()
    }

    /// Element at `i` (cloned), `None` when out of range.
    pub fn get(&self, i: usize) -> Option<Value> {
        self.items.borrow().get(i).cloned()
    }

    /// The address of the element vector (compiled code reads elements in place).
    pub fn items_ptr(&self) -> *mut Vec<Value> {
        self.items.as_ptr()
    }

    /// Replaces the element at `i`; returns `false` when out of range.
    pub fn set(&self, i: usize, v: Value) -> bool {
        match self.items.borrow_mut().get_mut(i) {
            Some(slot) => {
                *slot = v;
                true
            }
            None => false,
        }
    }

    /// Read access to the elements. Do not hold it across calls into user code.
    pub fn borrow(&self) -> Ref<'_, Vec<Value>> {
        self.items.borrow()
    }

    /// A snapshot copy of the elements.
    pub fn to_vec(&self) -> Vec<Value> {
        self.items.borrow().clone()
    }

    /// Appends an element (RAM +1).
    pub fn push(&self, v: Value) -> Result<(), RuntimeError> {
        self.items.borrow_mut().push(v);
        self.grow(1)
    }

    /// Appends all `values` (RAM + their count).
    pub fn extend(&self, values: Vec<Value>) -> Result<(), RuntimeError> {
        let n = values.len() as i64;
        self.items.borrow_mut().extend(values);
        self.grow(n)
    }

    /// Inserts at `i` (`i <= len`), RAM +1.
    pub fn insert(&self, i: usize, v: Value) -> Result<(), RuntimeError> {
        self.items.borrow_mut().insert(i, v);
        self.grow(1)
    }

    /// Removes and returns the element at `i` (`i < len`), RAM −1.
    pub fn remove(&self, i: usize) -> Option<Value> {
        let mut items = self.items.borrow_mut();
        if i >= items.len() {
            return None;
        }
        let v = items.remove(i);
        drop(items);
        self.shrink(1);
        Some(v)
    }

    /// Removes and returns the last element.
    pub fn pop(&self) -> Option<Value> {
        let v = self.items.borrow_mut().pop();
        if v.is_some() {
            self.shrink(1);
        }
        v
    }

    /// Removes every element.
    pub fn clear(&self) {
        let n = {
            let mut items = self.items.borrow_mut();
            let n = items.len();
            items.clear();
            n
        };
        self.shrink(n as i64);
    }

    /// Replaces the whole content (RAM re-synchronised to 11 + new size).
    pub fn replace_all(&self, values: Vec<Value>) -> Result<(), RuntimeError> {
        *self.items.borrow_mut() = values;
        self.resync()
    }

    /// In-place modification that does not change the size (sort, reverse, fill…).
    pub fn modify<R>(&self, f: impl FnOnce(&mut Vec<Value>) -> R) -> Result<R, RuntimeError> {
        let r = f(&mut self.items.borrow_mut());
        self.resync()?;
        Ok(r)
    }
}

impl Drop for Array {
    fn drop(&mut self) {
        self.ram.free(self.units.get());
        self.ram.unregister(self.slot);
        release(std::mem::take(self.items.get_mut()).into_iter());
    }
}

impl Contents for Array {
    fn visit(&self, f: &mut dyn FnMut(&Value)) -> bool {
        let Ok(items) = self.items.try_borrow() else {
            return false;
        };
        items.iter().for_each(f);
        true
    }

    fn take_contents(&self, out: &mut Vec<Value>) {
        if let Ok(mut items) = self.items.try_borrow_mut() {
            out.append(&mut items);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Maps

/// Operations of looking `key` up in a hash table (operations §3.5): hashing then comparing a
/// long string or a big integer reads all of it, `⌊length / 64⌋` for a string,
/// `⌊bits / 512⌋` for a big integer; free for every other key.
pub fn key_cost(key: &Value) -> i64 {
    match key {
        Value::Str(s) if s.len() >= crate::render::STRING_CHARS_PER_OPERATION => {
            (s.len() / crate::render::STRING_CHARS_PER_OPERATION) as i64
        }
        Value::Big(b) => crate::bigops::key_cost(&b.value),
        _ => 0,
    }
}

/// Bills a hash-key lookup on the AI's counter (unchecked, like the reference's).
#[inline]
fn bill_key(ram: &Ram, key: &Value) {
    if matches!(key, Value::Str(_) | Value::Big(_)) {
        let n = key_cost(key);
        if n > 0 {
            ram.charge_unchecked(n);
        }
    }
}

/// An insertion-ordered map with Java key equality (v4+). RAM: 15 + 2 per entry.
pub struct Map {
    entries: RefCell<IndexMap<Key, Value, FxBuild>>,
    mods: Cell<u64>,
    units: Cell<i64>,
    ram: Ram,
    /// Slot in the RAM handle's registry of live containers.
    slot: u32,
}

impl Map {
    /// A new empty map.
    pub fn new(ram: &Ram) -> Result<Rc<Map>, RuntimeError> {
        ram.next_object_id();
        let m = Rc::new_cyclic(|me: &Weak<Map>| Map {
            entries: RefCell::new(IndexMap::default()),
            mods: Cell::new(0),
            units: Cell::new(RAM_MAP_BASE),
            ram: ram.clone(),
            slot: ram.register(me.clone()),
        });
        ram.alloc(RAM_MAP_BASE)?;
        Ok(m)
    }

    /// A new map from entries (later duplicates overwrite in place).
    pub fn from_entries(ram: &Ram, entries: Vec<(Value, Value)>) -> Result<Rc<Map>, RuntimeError> {
        let m = Map::new(ram)?;
        for (k, v) in entries {
            m.insert(k, v)?;
        }
        Ok(m)
    }

    /// The RAM handle.
    pub fn ram(&self) -> &Ram {
        &self.ram
    }

    /// Structural modification counter (Java `modCount`).
    pub fn mod_count(&self) -> u64 {
        self.mods.get()
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.borrow().len()
    }

    /// Whether the map is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.borrow().is_empty()
    }

    /// Value at `key` (the key lookup is billed, [`key_cost`]).
    pub fn get(&self, key: &Value) -> Option<Value> {
        bill_key(&self.ram, key);
        self.entries.borrow().get(&Key(key.clone())).cloned()
    }

    /// Whether `key` is present (billed, [`key_cost`]).
    pub fn contains_key(&self, key: &Value) -> bool {
        bill_key(&self.ram, key);
        self.entries.borrow().contains_key(&Key(key.clone()))
    }

    /// Insert or overwrite (an existing key keeps its position). Returns the previous value.
    /// The key lookup is billed ([`key_cost`]).
    pub fn insert(&self, key: Value, value: Value) -> Result<Option<Value>, RuntimeError> {
        bill_key(&self.ram, &key);
        self.insert_unbilled(key, value)
    }

    /// [`Map::insert`] without billing the key lookup (the caller already paid for it).
    pub fn insert_unbilled(&self, key: Value, value: Value) -> Result<Option<Value>, RuntimeError> {
        let (prev, new) = {
            let mut e = self.entries.borrow_mut();
            let len = e.len();
            let prev = e.insert(Key(key), value);
            (prev, e.len() > len)
        };
        if new {
            self.mods.set(self.mods.get() + 1);
            self.units.set(self.units.get() + RAM_MAP_ENTRY);
            self.ram.alloc(RAM_MAP_ENTRY)?;
        }
        Ok(prev)
    }

    /// Overwrites the value of an existing key (no structural change); `false` if absent.
    /// The key lookup is billed ([`key_cost`]).
    pub fn replace_existing(&self, key: &Value, value: Value) -> Option<Value> {
        bill_key(&self.ram, key);
        let mut e = self.entries.borrow_mut();
        e.get_mut(&Key(key.clone()))
            .map(|slot| std::mem::replace(slot, value))
    }

    /// Removes a key, returning its value (billed, [`key_cost`]).
    pub fn remove(&self, key: &Value) -> Option<Value> {
        bill_key(&self.ram, key);
        self.remove_unbilled(key)
    }

    /// [`Map::remove`] without billing the key lookup (removal while iterating).
    pub fn remove_unbilled(&self, key: &Value) -> Option<Value> {
        let v = self.entries.borrow_mut().shift_remove(&Key(key.clone()));
        if v.is_some() {
            self.mods.set(self.mods.get() + 1);
            self.units.set(self.units.get() - RAM_MAP_ENTRY);
            self.ram.free(RAM_MAP_ENTRY);
        }
        v
    }

    /// Removes every entry.
    pub fn clear(&self) {
        let n = {
            let mut e = self.entries.borrow_mut();
            let n = e.len();
            e.clear();
            n
        };
        self.mods.set(self.mods.get() + 1);
        self.units.set(self.units.get() - RAM_MAP_ENTRY * n as i64);
        self.ram.free(RAM_MAP_ENTRY * n as i64);
    }

    /// Entry at insertion position `i`.
    pub fn entry_at(&self, i: usize) -> Option<(Value, Value)> {
        self.entries
            .borrow()
            .get_index(i)
            .map(|(k, v)| (k.0.clone(), v.clone()))
    }

    /// Position of a key.
    pub fn index_of(&self, key: &Value) -> Option<usize> {
        self.entries.borrow().get_index_of(&Key(key.clone()))
    }

    /// Snapshot of the entries in order.
    pub fn entries(&self) -> Vec<(Value, Value)> {
        self.entries
            .borrow()
            .iter()
            .map(|(k, v)| (k.0.clone(), v.clone()))
            .collect()
    }

    /// Snapshot of the keys in order.
    pub fn keys(&self) -> Vec<Value> {
        self.entries.borrow().keys().map(|k| k.0.clone()).collect()
    }

    /// Snapshot of the values in order.
    pub fn values(&self) -> Vec<Value> {
        self.entries.borrow().values().cloned().collect()
    }

    /// Overwrites every value (no structural change).
    pub fn fill(&self, value: &Value) {
        for v in self.entries.borrow_mut().values_mut() {
            *v = value.clone();
        }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        self.ram.free(self.units.get());
        self.ram.unregister(self.slot);
        let entries = std::mem::take(self.entries.get_mut());
        release(entries.into_iter().flat_map(|(k, v)| [k.0, v]));
    }
}

impl Contents for Map {
    fn visit(&self, f: &mut dyn FnMut(&Value)) -> bool {
        let Ok(entries) = self.entries.try_borrow() else {
            return false;
        };
        for (k, v) in entries.iter() {
            f(&k.0);
            f(v);
        }
        true
    }

    fn take_contents(&self, out: &mut Vec<Value>) {
        if let Ok(mut entries) = self.entries.try_borrow_mut() {
            out.extend(
                std::mem::take(&mut *entries)
                    .into_iter()
                    .flat_map(|(k, v)| [k.0, v]),
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Sets

/// An insertion-ordered set with Java element equality. RAM: 18 + 1 per element.
pub struct Set {
    items: RefCell<IndexSet<Key, FxBuild>>,
    mods: Cell<u64>,
    units: Cell<i64>,
    ram: Ram,
    /// Slot in the RAM handle's registry of live containers.
    slot: u32,
}

impl Set {
    /// A new empty set.
    pub fn new(ram: &Ram) -> Result<Rc<Set>, RuntimeError> {
        ram.next_object_id();
        let s = Rc::new_cyclic(|me: &Weak<Set>| Set {
            items: RefCell::new(IndexSet::default()),
            mods: Cell::new(0),
            units: Cell::new(RAM_SET_BASE),
            ram: ram.clone(),
            slot: ram.register(me.clone()),
        });
        ram.alloc(RAM_SET_BASE)?;
        Ok(s)
    }

    /// A new set from elements in order (duplicates ignored).
    pub fn from_values(ram: &Ram, values: Vec<Value>) -> Result<Rc<Set>, RuntimeError> {
        let s = Set::new(ram)?;
        for v in values {
            s.insert(v)?;
        }
        Ok(s)
    }

    /// [`Set::from_values`] without billing the lookups.
    pub fn from_values_unbilled(ram: &Ram, values: Vec<Value>) -> Result<Rc<Set>, RuntimeError> {
        let s = Set::new(ram)?;
        for v in values {
            s.insert_unbilled(v)?;
        }
        Ok(s)
    }

    /// Bills the lookups of every element of `values` (adding them all to some set).
    pub fn bill_keys(ram: &Ram, values: &[Value]) {
        for v in values {
            bill_key(ram, v);
        }
    }

    /// The RAM handle.
    pub fn ram(&self) -> &Ram {
        &self.ram
    }

    /// Structural modification counter.
    pub fn mod_count(&self) -> u64 {
        self.mods.get()
    }

    /// Number of elements.
    pub fn len(&self) -> usize {
        self.items.borrow().len()
    }

    /// Whether the set is empty.
    pub fn is_empty(&self) -> bool {
        self.items.borrow().is_empty()
    }

    /// Membership (Java equality; billed, [`key_cost`]).
    pub fn contains(&self, v: &Value) -> bool {
        bill_key(&self.ram, v);
        self.contains_unbilled(v)
    }

    /// [`Set::contains`] without billing the lookup.
    pub fn contains_unbilled(&self, v: &Value) -> bool {
        self.items.borrow().contains(&Key(v.clone()))
    }

    /// Adds an element; `true` if it was absent (billed, [`key_cost`]).
    pub fn insert(&self, v: Value) -> Result<bool, RuntimeError> {
        bill_key(&self.ram, &v);
        self.insert_unbilled(v)
    }

    /// [`Set::insert`] without billing the lookup (a plain Java collection in the reference).
    pub fn insert_unbilled(&self, v: Value) -> Result<bool, RuntimeError> {
        let added = self.items.borrow_mut().insert(Key(v));
        if added {
            self.mods.set(self.mods.get() + 1);
            self.units.set(self.units.get() + 1);
            self.ram.alloc(1)?;
        }
        Ok(added)
    }

    /// Removes an element; `true` if it was present (billed, [`key_cost`]).
    pub fn remove(&self, v: &Value) -> bool {
        bill_key(&self.ram, v);
        self.remove_unbilled(v)
    }

    /// [`Set::remove`] without billing the lookup (removal while iterating).
    pub fn remove_unbilled(&self, v: &Value) -> bool {
        let removed = self.items.borrow_mut().shift_remove(&Key(v.clone()));
        if removed {
            self.mods.set(self.mods.get() + 1);
            self.units.set(self.units.get() - 1);
            self.ram.free(1);
        }
        removed
    }

    /// Removes every element.
    pub fn clear(&self) {
        let n = {
            let mut s = self.items.borrow_mut();
            let n = s.len();
            s.clear();
            n
        };
        self.mods.set(self.mods.get() + 1);
        self.units.set(self.units.get() - n as i64);
        self.ram.free(n as i64);
    }

    /// Element at insertion position `i`.
    pub fn get_index(&self, i: usize) -> Option<Value> {
        self.items.borrow().get_index(i).map(|k| k.0.clone())
    }

    /// Snapshot of the elements in order.
    pub fn values(&self) -> Vec<Value> {
        self.items.borrow().iter().map(|k| k.0.clone()).collect()
    }
}

impl Drop for Set {
    fn drop(&mut self) {
        self.ram.free(self.units.get());
        self.ram.unregister(self.slot);
        release(
            std::mem::take(self.items.get_mut())
                .into_iter()
                .map(|k| k.0),
        );
    }
}

impl Contents for Set {
    fn visit(&self, f: &mut dyn FnMut(&Value)) -> bool {
        let Ok(items) = self.items.try_borrow() else {
            return false;
        };
        items.iter().for_each(|k| f(&k.0));
        true
    }

    fn take_contents(&self, out: &mut Vec<Value>) {
        if let Ok(mut items) = self.items.try_borrow_mut() {
            out.extend(std::mem::take(&mut *items).into_iter().map(|k| k.0));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Intervals

/// Interval bounds: integer bounds use `i64::MIN` / `i64::MAX` as −∞ / +∞.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Bounds {
    /// Integer interval.
    Int(i64, i64),
    /// Real interval.
    Real(f64, f64),
}

/// An immutable interval (semantics §7.4, stdlib §9). Compared by identity.
#[derive(Debug, Clone, PartialEq)]
pub struct Interval {
    /// Bounds.
    pub bounds: Bounds,
    /// Whether the lower bound is included.
    pub left_closed: bool,
    /// Whether the upper bound is included.
    pub right_closed: bool,
}

impl Interval {
    /// An integer interval; closing an infinite bound is the fatal `INTERVAL_INFINITE_CLOSED`.
    pub fn int(
        from: i64,
        to: i64,
        left_closed: bool,
        right_closed: bool,
    ) -> Result<Interval, RuntimeError> {
        if (left_closed && from == i64::MIN) || (right_closed && to == i64::MAX) {
            return Err(RuntimeError::new(ErrorCode::IntervalInfiniteClosed));
        }
        Ok(Interval {
            bounds: Bounds::Int(from, to),
            left_closed,
            right_closed,
        })
    }

    /// A real interval; closing an infinite bound is the fatal `INTERVAL_INFINITE_CLOSED`.
    pub fn real(
        from: f64,
        to: f64,
        left_closed: bool,
        right_closed: bool,
    ) -> Result<Interval, RuntimeError> {
        if (left_closed && from == f64::NEG_INFINITY) || (right_closed && to == f64::INFINITY) {
            return Err(RuntimeError::new(ErrorCode::IntervalInfiniteClosed));
        }
        Ok(Interval {
            bounds: Bounds::Real(from, to),
            left_closed,
            right_closed,
        })
    }

    /// `[..]`: the empty real interval `]0.0..0.0[`.
    pub fn empty_real() -> Interval {
        Interval {
            bounds: Bounds::Real(0.0, 0.0),
            left_closed: false,
            right_closed: false,
        }
    }

    /// An empty integer interval (`]0..0[`), used as a default value.
    pub fn empty_int() -> Interval {
        Interval {
            bounds: Bounds::Int(0, 0),
            left_closed: false,
            right_closed: false,
        }
    }

    /// Whether this is an integer interval.
    pub fn is_int(&self) -> bool {
        matches!(self.bounds, Bounds::Int(..))
    }

    /// Empty iff `to < from`, or `from == to` with at least one open side.
    pub fn is_empty(&self) -> bool {
        let both = self.left_closed && self.right_closed;
        match self.bounds {
            Bounds::Int(f, t) => t < f || (f == t && !both),
            Bounds::Real(f, t) => t < f || (f == t && !both),
        }
    }

    /// Lower bound is finite.
    pub fn is_left_bounded(&self) -> bool {
        match self.bounds {
            Bounds::Int(f, _) => f != i64::MIN,
            Bounds::Real(f, _) => f != f64::NEG_INFINITY,
        }
    }

    /// Upper bound is finite.
    pub fn is_right_bounded(&self) -> bool {
        match self.bounds {
            Bounds::Int(_, t) => t != i64::MAX,
            Bounds::Real(_, t) => t != f64::INFINITY,
        }
    }

    /// Both bounds finite.
    pub fn is_bounded(&self) -> bool {
        self.is_left_bounded() && self.is_right_bounded()
    }

    /// `intervalSize`: the span `to − from` (0 when empty, `MAX`/`∞` when unbounded).
    pub fn size(&self) -> Value {
        match self.bounds {
            Bounds::Int(f, t) => {
                if self.is_empty() {
                    Value::Int(0)
                } else if !self.is_bounded() {
                    Value::Int(i64::MAX)
                } else {
                    Value::Int(t.checked_sub(f).unwrap_or(i64::MAX))
                }
            }
            Bounds::Real(f, t) => {
                if self.is_empty() {
                    Value::Real(0.0)
                } else if !self.is_bounded() {
                    Value::Real(f64::INFINITY)
                } else {
                    Value::Real(t - f)
                }
            }
        }
    }

    /// Integer interval first element (`from`, or `from + 1` when left-open).
    pub fn first_int(&self) -> Option<i64> {
        match self.bounds {
            Bounds::Int(f, _) => Some(if self.left_closed {
                f
            } else {
                f.wrapping_add(1)
            }),
            Bounds::Real(..) => None,
        }
    }

    /// Integer interval last element (`to`, or `to − 1` when right-open).
    pub fn last_int(&self) -> Option<i64> {
        match self.bounds {
            Bounds::Int(_, t) => Some(if self.right_closed {
                t
            } else {
                t.wrapping_sub(1)
            }),
            Bounds::Real(..) => None,
        }
    }

    /// Membership of an integer (stdlib §9.4).
    pub fn contains_int(&self, x: i64) -> bool {
        match self.bounds {
            Bounds::Int(f, t) => {
                let left = if f == i64::MIN {
                    true
                } else if self.left_closed {
                    f <= x
                } else {
                    f < x
                };
                let right = if t == i64::MAX {
                    true
                } else if self.right_closed {
                    x <= t
                } else {
                    x < t
                };
                left && right
            }
            Bounds::Real(..) => self.contains_real(x as f64),
        }
    }

    /// Membership of a real (stdlib §9.4): integer bounds compared in double precision, `±∞`
    /// matches an infinite side.
    pub fn contains_real(&self, x: f64) -> bool {
        let (f, t, lb, rb) = match self.bounds {
            Bounds::Int(f, t) => (f as f64, t as f64, f != i64::MIN, t != i64::MAX),
            Bounds::Real(f, t) => (f, t, f != f64::NEG_INFINITY, t != f64::INFINITY),
        };
        let left = if !lb && x == f64::NEG_INFINITY {
            true
        } else if self.left_closed {
            f <= x
        } else {
            f < x
        };
        let right = if !rb && x == f64::INFINITY {
            true
        } else if self.right_closed {
            x <= t
        } else {
            x < t
        };
        left && right
    }
}

// ---------------------------------------------------------------------------------------------
// Objects, classes, instances, functions

/// Member visibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Visibility {
    /// Public (default).
    #[default]
    Public,
    /// Protected.
    Protected,
    /// Private.
    Private,
}

/// A field of an anonymous object.
#[derive(Debug, Clone)]
pub struct ObjectField {
    /// Current value.
    pub value: Value,
    /// Visibility flag (kept by `clone`).
    pub visibility: Visibility,
    /// Final flag (kept by `clone`).
    pub is_final: bool,
}

/// An anonymous object (`{a: 1}`), fields in insertion order. RAM: 18 + 2 per field.
pub struct Object {
    fields: RefCell<IndexMap<LStr, ObjectField, FxBuild>>,
    units: Cell<i64>,
    ram: Ram,
    /// Slot in the RAM handle's registry of live containers.
    slot: u32,
}

impl Object {
    /// A new empty object.
    pub fn new(ram: &Ram) -> Result<Rc<Object>, RuntimeError> {
        ram.next_object_id();
        let o = Rc::new_cyclic(|me: &Weak<Object>| Object {
            fields: RefCell::new(IndexMap::default()),
            units: Cell::new(RAM_OBJECT_BASE),
            ram: ram.clone(),
            slot: ram.register(me.clone()),
        });
        ram.alloc(RAM_OBJECT_BASE)?;
        Ok(o)
    }

    /// The RAM handle.
    pub fn ram(&self) -> &Ram {
        &self.ram
    }

    /// Number of fields.
    pub fn len(&self) -> usize {
        self.fields.borrow().len()
    }

    /// Whether the object has no field.
    pub fn is_empty(&self) -> bool {
        self.fields.borrow().is_empty()
    }

    /// Field value.
    pub fn get(&self, name: &LStr) -> Option<Value> {
        self.fields.borrow().get(name).map(|f| f.value.clone())
    }

    /// Field with its flags.
    pub fn field(&self, name: &LStr) -> Option<ObjectField> {
        self.fields.borrow().get(name).cloned()
    }

    /// Whether the field exists.
    pub fn has(&self, name: &LStr) -> bool {
        self.fields.borrow().contains_key(name)
    }

    /// Sets a field value, creating it at the end when absent (RAM +2 for a new field).
    ///
    /// The field-box charge `C(1)` of a new field (operations §3.10) is the caller's
    /// responsibility (see [`crate::access::object_set`]).
    pub fn set(&self, name: LStr, value: Value) -> Result<bool, RuntimeError> {
        let created = {
            let mut f = self.fields.borrow_mut();
            match f.get_mut(&name) {
                Some(field) => {
                    field.value = value;
                    false
                }
                None => {
                    f.insert(
                        name,
                        ObjectField {
                            value,
                            visibility: Visibility::Public,
                            is_final: false,
                        },
                    );
                    true
                }
            }
        };
        if created {
            self.units.set(self.units.get() + RAM_OBJECT_FIELD);
            self.ram.alloc(RAM_OBJECT_FIELD)?;
        }
        Ok(created)
    }

    /// Inserts a field with explicit flags (RAM +2 when new).
    pub fn set_field(&self, name: LStr, field: ObjectField) -> Result<(), RuntimeError> {
        let created = self.fields.borrow_mut().insert(name, field).is_none();
        if created {
            self.units.set(self.units.get() + RAM_OBJECT_FIELD);
            self.ram.alloc(RAM_OBJECT_FIELD)?;
        }
        Ok(())
    }

    /// Snapshot of `(name, field)` pairs in order.
    pub fn fields(&self) -> Vec<(LStr, ObjectField)> {
        self.fields
            .borrow()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        self.ram.free(self.units.get());
        self.ram.unregister(self.slot);
        release(
            std::mem::take(self.fields.get_mut())
                .into_values()
                .map(|f| f.value),
        );
    }
}

impl Contents for Object {
    fn visit(&self, f: &mut dyn FnMut(&Value)) -> bool {
        let Ok(fields) = self.fields.try_borrow() else {
            return false;
        };
        fields.values().for_each(|field| f(&field.value));
        true
    }

    fn take_contents(&self, out: &mut Vec<Value>) {
        if let Ok(mut fields) = self.fields.try_borrow_mut() {
            out.extend(std::mem::take(&mut *fields).into_values().map(|f| f.value));
        }
    }
}

/// Built-in class values (semantics §2.11, stdlib §14.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltinClass {
    /// `Value`, root of the hierarchy.
    Value,
    /// `Null`.
    Null,
    /// `Boolean`.
    Boolean,
    /// `Number`.
    Number,
    /// `Real` (parent: Number).
    Real,
    /// `Integer` (parent: Real).
    Integer,
    /// `BigInteger` (parent: Number).
    BigInteger,
    /// `Array`.
    Array,
    /// `Map`.
    Map,
    /// `Interval`.
    Interval,
    /// `Set`.
    Set,
    /// `String`.
    String,
    /// `Object`.
    Object,
    /// `Function`.
    Function,
    /// `Class`.
    Class,
    /// `JSON` (no parent).
    Json,
    /// `System` (no parent).
    System,
    /// `Math` (v5, no parent).
    Math,
}

impl BuiltinClass {
    /// All built-in classes.
    pub const ALL: [BuiltinClass; 18] = [
        BuiltinClass::Value,
        BuiltinClass::Null,
        BuiltinClass::Boolean,
        BuiltinClass::Number,
        BuiltinClass::Real,
        BuiltinClass::Integer,
        BuiltinClass::BigInteger,
        BuiltinClass::Array,
        BuiltinClass::Map,
        BuiltinClass::Interval,
        BuiltinClass::Set,
        BuiltinClass::String,
        BuiltinClass::Object,
        BuiltinClass::Function,
        BuiltinClass::Class,
        BuiltinClass::Json,
        BuiltinClass::System,
        BuiltinClass::Math,
    ];

    /// The class name.
    pub fn name(self) -> &'static str {
        match self {
            BuiltinClass::Value => "Value",
            BuiltinClass::Null => "Null",
            BuiltinClass::Boolean => "Boolean",
            BuiltinClass::Number => "Number",
            BuiltinClass::Real => "Real",
            BuiltinClass::Integer => "Integer",
            BuiltinClass::BigInteger => "BigInteger",
            BuiltinClass::Array => "Array",
            BuiltinClass::Map => "Map",
            BuiltinClass::Interval => "Interval",
            BuiltinClass::Set => "Set",
            BuiltinClass::String => "String",
            BuiltinClass::Object => "Object",
            BuiltinClass::Function => "Function",
            BuiltinClass::Class => "Class",
            BuiltinClass::Json => "JSON",
            BuiltinClass::System => "System",
            BuiltinClass::Math => "Math",
        }
    }

    /// The parent built-in class.
    pub fn parent(self) -> Option<BuiltinClass> {
        match self {
            BuiltinClass::Value
            | BuiltinClass::Json
            | BuiltinClass::System
            | BuiltinClass::Math => None,
            BuiltinClass::Real | BuiltinClass::BigInteger => Some(BuiltinClass::Number),
            BuiltinClass::Integer => Some(BuiltinClass::Real),
            _ => Some(BuiltinClass::Value),
        }
    }
}

/// Declaration of a class field.
#[derive(Debug, Clone)]
pub struct FieldDecl {
    /// Field name.
    pub name: Rc<str>,
    /// Visibility.
    pub visibility: Visibility,
    /// Whether the field is final.
    pub is_final: bool,
}

impl FieldDecl {
    /// A public, non-final field.
    pub fn public(name: &str) -> FieldDecl {
        FieldDecl {
            name: Rc::from(name),
            visibility: Visibility::Public,
            is_final: false,
        }
    }
}

/// A class value. User classes are built by the interpreter; method bodies live in the
/// interpreter (reachable through `payload`), the runtime only needs the data layout.
pub struct ClassDef {
    /// Class name.
    pub name: Rc<str>,
    /// Parent class (`extends`).
    pub parent: Option<Rc<ClassDef>>,
    /// `Some` for built-in classes.
    pub builtin: Option<BuiltinClass>,
    /// Own instance fields in declaration order.
    pub fields: Vec<FieldDecl>,
    /// Own static fields in declaration order.
    pub static_fields: Vec<FieldDecl>,
    /// Static field values, aligned with `static_fields`.
    pub statics: RefCell<Vec<Value>>,
    /// Own instance method names (reflection `C.methods`).
    pub methods: Vec<Rc<str>>,
    /// Own static method names (reflection `C.staticMethods`).
    pub static_methods: Vec<Rc<str>>,
    /// Interpreter-owned data (method tables, AST…).
    pub payload: Option<Rc<dyn Any>>,
}

impl fmt::Debug for ClassDef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<class {}>", self.name)
    }
}

impl ClassDef {
    /// A user class without statics or methods (convenience constructor).
    pub fn user(name: &str, parent: Option<Rc<ClassDef>>, fields: Vec<FieldDecl>) -> ClassDef {
        ClassDef {
            name: Rc::from(name),
            parent,
            builtin: None,
            fields,
            static_fields: Vec::new(),
            statics: RefCell::new(Vec::new()),
            methods: Vec::new(),
            static_methods: Vec::new(),
            payload: None,
        }
    }

    /// The hierarchy from the root class down to `self`.
    pub fn chain(&self) -> Vec<&ClassDef> {
        let mut v = vec![self];
        let mut c = self;
        while let Some(p) = c.parent.as_deref() {
            v.push(p);
            c = p;
        }
        v.reverse();
        v
    }

    /// Every instance field of the hierarchy, root class first, in declaration order. This is
    /// the layout of [`Instance`] fields.
    pub fn all_fields(&self) -> Vec<FieldDecl> {
        self.chain()
            .into_iter()
            .flat_map(|c| c.fields.iter().cloned())
            .collect()
    }

    /// Number of instance fields of the whole hierarchy.
    pub fn field_count(&self) -> usize {
        let mut n = 0;
        let mut c = Some(self);
        while let Some(k) = c {
            n += k.fields.len();
            c = k.parent.as_deref();
        }
        n
    }

    /// Index of a field in the instance layout (the most derived declaration wins).
    pub fn field_index(&self, name: &str) -> Option<usize> {
        // The layout is root first: walk up from `self`, the fields of each class ending
        // where those of its descendants begin.
        let mut end = self.field_count();
        let mut c = Some(self);
        while let Some(k) = c {
            let start = end - k.fields.len();
            if let Some(i) = k.fields.iter().rposition(|f| &*f.name == name) {
                return Some(start + i);
            }
            end = start;
            c = k.parent.as_deref();
        }
        None
    }

    /// Whether `self` is `other` or one of its descendants (identity on class values).
    pub fn is_subclass_of(&self, other: &ClassDef) -> bool {
        let mut c = Some(self);
        while let Some(k) = c {
            if std::ptr::eq(k, other) {
                return true;
            }
            c = k.parent.as_deref();
        }
        false
    }
}

/// An instance of a user class. Fields follow [`ClassDef::all_fields`].
/// RAM: 9 + 2 per field.
pub struct Instance {
    /// The class.
    pub class: Rc<ClassDef>,
    /// The object id ([`Ram::next_object_id`]).
    pub id: i64,
    fields: RefCell<Vec<Value>>,
    units: Cell<i64>,
    ram: Ram,
    /// Slot in the RAM handle's registry of live containers.
    slot: u32,
}

impl Instance {
    /// A new instance with the given field values (must match the class layout).
    pub fn new(
        ram: &Ram,
        class: Rc<ClassDef>,
        fields: Vec<Value>,
    ) -> Result<Rc<Instance>, RuntimeError> {
        let units = RAM_INSTANCE_BASE + RAM_INSTANCE_FIELD * fields.len() as i64;
        let id = ram.next_object_id();
        let i = Rc::new_cyclic(|me: &Weak<Instance>| Instance {
            class,
            id,
            fields: RefCell::new(fields),
            units: Cell::new(units),
            ram: ram.clone(),
            slot: ram.register(me.clone()),
        });
        ram.alloc(units)?;
        Ok(i)
    }

    /// The RAM handle.
    pub fn ram(&self) -> &Ram {
        &self.ram
    }

    /// Field value by layout index.
    pub fn get(&self, i: usize) -> Option<Value> {
        self.fields.borrow().get(i).cloned()
    }

    /// The address of the field vector (compiled code reads fields in place; the vector is
    /// never resized after construction).
    pub fn fields_ptr(&self) -> *mut Vec<Value> {
        self.fields.as_ptr()
    }

    /// Sets a field by layout index.
    pub fn set(&self, i: usize, v: Value) -> bool {
        match self.fields.borrow_mut().get_mut(i) {
            Some(slot) => {
                *slot = v;
                true
            }
            None => false,
        }
    }

    /// Number of fields.
    pub fn len(&self) -> usize {
        self.fields.borrow().len()
    }

    /// Whether the instance has no field.
    pub fn is_empty(&self) -> bool {
        self.fields.borrow().is_empty()
    }

    /// Snapshot of the field values.
    pub fn values(&self) -> Vec<Value> {
        self.fields.borrow().clone()
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.ram.free(self.units.get());
        self.ram.unregister(self.slot);
        release(std::mem::take(self.fields.get_mut()).into_iter());
    }
}

impl Contents for Instance {
    fn visit(&self, f: &mut dyn FnMut(&Value)) -> bool {
        let Ok(fields) = self.fields.try_borrow() else {
            return false;
        };
        fields.iter().for_each(f);
        true
    }

    /// The fields become `null` (compiled code reads them in place, by layout index).
    fn take_contents(&self, out: &mut Vec<Value>) {
        if let Ok(mut fields) = self.fields.try_borrow_mut() {
            out.extend(fields.iter_mut().map(std::mem::take));
        }
    }
}

/// How a function value prints (semantics §5.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FunctionName {
    /// `#Anonymous Function`.
    Anonymous,
    /// `#Function name` (named user function).
    Named(Rc<str>),
    /// `#Function Class.method`.
    Method {
        /// Class name.
        class: Rc<str>,
        /// Method name.
        method: Rc<str>,
    },
    /// `#Function name` for a system function used as a value.
    System(&'static str),
}

impl fmt::Display for FunctionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FunctionName::Anonymous => write!(f, "#Anonymous Function"),
            FunctionName::Named(n) => write!(f, "#Function {n}"),
            FunctionName::Method { class, method } => write!(f, "#Function {class}.{method}"),
            FunctionName::System(n) => write!(f, "#Function {n}"),
        }
    }
}

/// A function value. The interpreter owns what `id` / `payload` designate (closure
/// environment, function body…).
pub struct Function {
    /// Opaque interpreter id.
    pub id: u64,
    /// Printed name.
    pub name: FunctionName,
    /// Receiver of a bound method (`o.m` read as a value).
    pub receiver: Option<Value>,
    /// Interpreter-owned data.
    pub payload: Option<Rc<dyn Any>>,
}

impl fmt::Debug for Function {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.name)
    }
}

impl Function {
    /// A system function used as a value.
    pub fn system(name: &'static str) -> Function {
        Function {
            id: 0,
            name: FunctionName::System(name),
            receiver: None,
            payload: None,
        }
    }

    /// The printed name (`#Function name`, `#Anonymous Function`…).
    pub fn display_name(&self) -> String {
        self.name.to_string()
    }

    /// Function identity: same value, or bound methods with the same receiver and name.
    pub fn same(self: &Rc<Self>, other: &Rc<Function>) -> bool {
        if Rc::ptr_eq(self, other) {
            return true;
        }
        match (&self.receiver, &other.receiver) {
            (Some(a), Some(b)) => a.same_ref(b) && self.name == other.name,
            _ => false,
        }
    }
}
