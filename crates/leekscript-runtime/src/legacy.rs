//! The legacy array of versions 1–3 (legacy spec §3) and the v1 copy rule (§4).
//!
//! One container type plays both the list and the map role: an insertion-ordered hash table
//! whose keys are integers or strings (other values — class instances, objects — are kept as
//! keys as is). Reading a missing key yields null, writing any key creates it at the end,
//! `push` uses the *next index* (one past the largest integer key ever created), and several
//! library operations renumber the integer keys (*reindex*).
//!
//! Representation: an [`IndexMap`] from [`Key`] (Java equality: `1` and `"1"` are different
//! keys) to the element value, plus the next index. Positional operations (`remove`,
//! `insert`, `shift`…) use the map's insertion order. Elements are plain values: the v1 cell
//! semantics (copies on store, `@` aliasing) are decided by the interpreter, not stored here.
//!
//! RAM (legacy spec §3.10): 6 units for the array, 12 per element. Operation charges
//! (operations §3.7): every lookup `U(2)`, every element creation `C(1)` then
//! `U(2 + ⌊⌊√size⌋ / 3⌋)` with the size after the creation; literals and copies pre-size the
//! table with `U(max(8, k) / 5)`.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use indexmap::IndexMap;

use crate::budget::Ram;
use crate::convert::longint;
use crate::ctx::{Ctx, Host};
use crate::error::{ErrorCode, RuntimeError};
use crate::operators::MAX_NATIVE_DEPTH;
use crate::value::{FxBuild, Key, Value};

/// RAM units of an empty legacy array.
pub const RAM_LEGACY_BASE: i64 = 6;
/// RAM units of each legacy-array element.
pub const RAM_LEGACY_ELEMENT: i64 = 12;

/// A legacy (v1–3) array.
pub struct LegacyArray {
    entries: RefCell<IndexMap<Key, Value, FxBuild>>,
    next: Cell<i64>,
    units: Cell<i64>,
    ram: Ram,
    /// Slot in the RAM handle's registry of live containers.
    slot: u32,
}

impl LegacyArray {
    /// A new empty array (RAM 6).
    pub fn new(ram: &Ram) -> Result<Rc<LegacyArray>, RuntimeError> {
        let a = Rc::new_cyclic(|me: &Weak<LegacyArray>| LegacyArray {
            entries: RefCell::new(IndexMap::default()),
            next: Cell::new(0),
            units: Cell::new(RAM_LEGACY_BASE),
            ram: ram.clone(),
            slot: ram.register(me.clone()),
        });
        ram.alloc(RAM_LEGACY_BASE)?;
        Ok(a)
    }

    /// The RAM handle the array accounts into.
    pub fn ram(&self) -> &Ram {
        &self.ram
    }

    /// Number of elements.
    pub fn len(&self) -> usize {
        self.entries.borrow().len()
    }

    /// Whether the array is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.borrow().is_empty()
    }

    /// The index `push` uses next.
    pub fn next_index(&self) -> i64 {
        self.next.get()
    }

    /// Value at a (normalised) key.
    pub fn get(&self, key: &Value) -> Option<Value> {
        self.entries.borrow().get(&Key(key.clone())).cloned()
    }

    /// The key object stored for a (normalised) key.
    pub fn stored_key(&self, key: &Value) -> Option<Value> {
        self.entries
            .borrow()
            .get_key_value(&Key(key.clone()))
            .map(|(k, _)| k.0.clone())
    }

    /// Whether a (normalised) key is present.
    pub fn contains_key(&self, key: &Value) -> bool {
        self.entries.borrow().contains_key(&Key(key.clone()))
    }

    /// Position of a (normalised) key in the sequence.
    pub fn index_of(&self, key: &Value) -> Option<usize> {
        self.entries.borrow().get_index_of(&Key(key.clone()))
    }

    /// `(key, value)` at sequence position `i`.
    pub fn entry_at(&self, i: usize) -> Option<(Value, Value)> {
        self.entries
            .borrow()
            .get_index(i)
            .map(|(k, v)| (k.0.clone(), v.clone()))
    }

    /// Value at sequence position `i`.
    pub fn value_at(&self, i: usize) -> Option<Value> {
        self.entries.borrow().get_index(i).map(|(_, v)| v.clone())
    }

    /// Snapshot of the entries in sequence order.
    pub fn entries(&self) -> Vec<(Value, Value)> {
        self.entries
            .borrow()
            .iter()
            .map(|(k, v)| (k.0.clone(), v.clone()))
            .collect()
    }

    /// Snapshot of the values in sequence order.
    pub fn values(&self) -> Vec<Value> {
        self.entries.borrow().values().cloned().collect()
    }

    /// Snapshot of the keys in sequence order.
    pub fn keys(&self) -> Vec<Value> {
        self.entries.borrow().keys().map(|k| k.0.clone()).collect()
    }

    fn note_key(&self, key: &Value) {
        if let Value::Int(k) = key
            && *k >= self.next.get()
        {
            self.next.set(k.wrapping_add(1));
        }
    }

    /// Writes a (normalised) key: replaces the value in place, or appends a new element
    /// (RAM +12). Returns whether an element was created. No operation charge.
    pub fn put(&self, key: Value, value: Value) -> Result<bool, RuntimeError> {
        {
            let mut e = self.entries.borrow_mut();
            if let Some(slot) = e.get_mut(&Key(key.clone())) {
                *slot = value;
                return Ok(false);
            }
        }
        self.grow(1)?;
        self.note_key(&key);
        self.entries.borrow_mut().insert(Key(key), value);
        Ok(true)
    }

    /// Creates a null element for a (normalised) key when absent (RAM +12); returns whether
    /// it was created.
    pub fn put_if_absent(&self, key: Value) -> Result<bool, RuntimeError> {
        if self.contains_key(&key) {
            return Ok(false);
        }
        self.put(key, Value::Null)
    }

    /// Replaces the value of an existing key; `false` when absent.
    pub fn set_existing(&self, key: &Value, value: Value) -> bool {
        match self.entries.borrow_mut().get_mut(&Key(key.clone())) {
            Some(slot) => {
                *slot = value;
                true
            }
            None => false,
        }
    }

    /// Replaces the value at sequence position `i`.
    pub fn set_at(&self, i: usize, value: Value) {
        if let Some((_, slot)) = self.entries.borrow_mut().get_index_mut(i) {
            *slot = value;
        }
    }

    /// Appends with key = next index (RAM +12). No operation charge.
    pub fn push_raw(&self, value: Value) -> Result<(), RuntimeError> {
        let k = self.next.get();
        self.put(Value::Int(k), value).map(|_| ())
    }

    /// Inserts an element at sequence position `i` (`i ≤ len`) under a key that must be
    /// absent (RAM +12).
    pub fn insert_at(&self, i: usize, key: Value, value: Value) -> Result<(), RuntimeError> {
        self.grow(1)?;
        self.note_key(&key);
        let mut e = self.entries.borrow_mut();
        let i = i.min(e.len());
        e.shift_insert(i, Key(key), value);
        Ok(())
    }

    /// Removes the element with a (normalised) key, keeping the order of the others.
    pub fn remove_key(&self, key: &Value) -> Option<Value> {
        let v = self.entries.borrow_mut().shift_remove(&Key(key.clone()));
        if v.is_some() {
            self.shrink(1);
        }
        v
    }

    /// Removes the element at sequence position `i`.
    pub fn remove_at(&self, i: usize) -> Option<(Value, Value)> {
        let r = self.entries.borrow_mut().shift_remove_index(i);
        if r.is_some() {
            self.shrink(1);
        }
        r.map(|(k, v)| (k.0, v))
    }

    /// Removes every element (the next index is reset).
    pub fn clear(&self) {
        let n = {
            let mut e = self.entries.borrow_mut();
            let n = e.len();
            e.clear();
            n
        };
        self.next.set(0);
        self.shrink(n as i64);
    }

    /// Gives the integer-keyed elements the keys 0, 1, 2… in sequence order (string keys are
    /// kept); the next index becomes their count (legacy spec §3.1.4). No charge.
    pub fn reindex(&self) {
        let mut e = self.entries.borrow_mut();
        let old = std::mem::take(&mut *e);
        let mut n = 0i64;
        for (k, v) in old {
            if matches!(k.0, Value::Int(_)) {
                e.insert(Key(Value::Int(n)), v);
                n += 1;
            } else {
                e.insert(k, v);
            }
        }
        self.next.set(n);
    }

    /// Replaces the whole sequence (same elements reordered or rebuilt); the next index is
    /// recomputed from the integer keys when `renumber` is false, else the array is
    /// reindexed. RAM re-synchronised.
    pub fn replace_entries(
        &self,
        entries: Vec<(Value, Value)>,
        renumber: bool,
    ) -> Result<(), RuntimeError> {
        let before = self.len() as i64;
        {
            let mut e = self.entries.borrow_mut();
            e.clear();
            for (k, v) in entries {
                e.insert(Key(k), v);
            }
        }
        let after = self.len() as i64;
        if after > before {
            self.grow(after - before)?;
        } else {
            self.shrink(before - after);
        }
        if renumber {
            self.reindex();
        } else {
            let mut next = self.next.get();
            for k in self.entries.borrow().keys() {
                if let Value::Int(i) = k.0
                    && i >= next
                {
                    next = i.wrapping_add(1);
                }
            }
            self.next.set(next);
        }
        Ok(())
    }

    /// Whether the keys are exactly 0, 1, …, n−1 in sequence order (printing, JSON).
    pub fn is_in_order(&self) -> bool {
        self.entries
            .borrow()
            .keys()
            .enumerate()
            .all(|(i, k)| matches!(k.0, Value::Int(x) if x == i as i64))
    }

    fn grow(&self, n: i64) -> Result<(), RuntimeError> {
        self.units.set(self.units.get() + n * RAM_LEGACY_ELEMENT);
        self.ram.alloc(n * RAM_LEGACY_ELEMENT)
    }

    fn shrink(&self, n: i64) {
        self.units.set(self.units.get() - n * RAM_LEGACY_ELEMENT);
        self.ram.free(n * RAM_LEGACY_ELEMENT);
    }
}

impl Drop for LegacyArray {
    fn drop(&mut self) {
        self.ram.free(self.units.get());
        self.ram.unregister(self.slot);
        let entries = std::mem::take(self.entries.get_mut());
        crate::value::release(entries.into_iter().flat_map(|(k, v)| [k.0, v]));
    }
}

impl crate::budget::Contents for LegacyArray {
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
// Charges

/// `U(2)`: one element lookup of `k` in `a`; finding a long string key stored as another
/// string object also pays its comparison (Java equality, operations §3.2).
pub fn lookup_charge(ctx: &mut Ctx, a: &LegacyArray, k: &Value) {
    ctx.charge_unchecked(2);
    if let Value::Str(s) = k
        && s.len() >= crate::render::STRING_CHARS_PER_OPERATION
        && let Some(Value::Str(stored)) = a.stored_key(k)
    {
        ctx.charge_unchecked(crate::render::string_equals_cost(&stored, s) as i64);
    }
}

/// Element creation: `C(1)` (element box) then `U(2 + ⌊⌊√size⌋ / 3⌋)`, `size` counted
/// after the creation.
pub fn create_charge(ctx: &mut Ctx, size: usize) -> Result<(), RuntimeError> {
    ctx.charge(1)?;
    let root = (size as f64).sqrt() as i64;
    ctx.charge_unchecked(2 + root / 3);
    Ok(())
}

/// Table pre-sizing `U(max(8, k) / 5)` (literals and copies with at least one value).
pub fn presize_charge(ctx: &mut Ctx, k: usize) {
    if k > 0 {
        ctx.charge_unchecked(8.max(k as i64) / 5);
    }
}

/// Key normalisation `transformKey` (legacy spec §3.1.2): integers and strings are kept,
/// class instances and objects are kept, anything else goes through to-integer.
pub fn key(ctx: &mut Ctx, k: &Value) -> Result<Value, RuntimeError> {
    Ok(match k {
        Value::Int(_) | Value::Str(_) | Value::Instance(_) | Value::Object(_) => k.clone(),
        other => Value::Int(longint(ctx, other)?),
    })
}

// ---------------------------------------------------------------------------------------------
// Operations with their charges

/// An array literal `[e₁, …]`: pre-sizing then one element creation per value.
pub fn literal(ctx: &mut Ctx, values: Vec<Value>) -> Result<Rc<LegacyArray>, RuntimeError> {
    let ram = ctx.ram.clone();
    let a = LegacyArray::new(&ram)?;
    presize_charge(ctx, values.len());
    for v in values {
        a.push_raw(v)?;
        create_charge(ctx, a.len())?;
    }
    Ok(a)
}

/// A key/value literal `[k : v, …]`: pre-sizing (`k` counts keys and values), then per
/// entry a lookup and, for a new key, a creation (a duplicate key overwrites in place).
pub fn literal_entries(
    ctx: &mut Ctx,
    entries: Vec<(Value, Value)>,
) -> Result<Rc<LegacyArray>, RuntimeError> {
    let ram = ctx.ram.clone();
    let a = LegacyArray::new(&ram)?;
    presize_charge(ctx, 2 * entries.len());
    for (k, v) in entries {
        let k = key(ctx, &k)?;
        lookup_charge(ctx, &a, &k);
        if a.put(k, v)? {
            create_charge(ctx, a.len())?;
        }
    }
    Ok(a)
}

/// An array built by a library function (no pre-sizing; one creation per value).
pub fn build(ctx: &mut Ctx, values: Vec<Value>) -> Result<Value, RuntimeError> {
    let ram = ctx.ram.clone();
    let a = LegacyArray::new(&ram)?;
    for v in values {
        a.push_raw(v)?;
        create_charge(ctx, a.len())?;
    }
    Ok(Value::Legacy(a))
}

/// An array built by a library function from entries, keeping their keys.
pub fn build_entries(ctx: &mut Ctx, entries: Vec<(Value, Value)>) -> Result<Value, RuntimeError> {
    let ram = ctx.ram.clone();
    let a = LegacyArray::new(&ram)?;
    for (k, v) in entries {
        lookup_charge(ctx, &a, &k);
        if a.put(k, v)? {
            create_charge(ctx, a.len())?;
        }
    }
    Ok(Value::Legacy(a))
}

/// `a[k]` read: lookup `U(2)`; a missing key reads null.
pub fn get(ctx: &mut Ctx, a: &LegacyArray, k: &Value) -> Result<Value, RuntimeError> {
    let k = key(ctx, k)?;
    lookup_charge(ctx, a, &k);
    Ok(a.get(&k).unwrap_or_default())
}

/// `a[k] = v`: lookup `U(2)`, creation when the key is new. Returns `v`.
pub fn set(ctx: &mut Ctx, a: &LegacyArray, k: &Value, v: Value) -> Result<Value, RuntimeError> {
    let k = key(ctx, k)?;
    lookup_charge(ctx, a, &k);
    if a.put(k, v.clone())? {
        create_charge(ctx, a.len())?;
    }
    Ok(v)
}

/// Appends with the next index (element creation, no lookup).
pub fn push(ctx: &mut Ctx, a: &LegacyArray, v: Value) -> Result<(), RuntimeError> {
    a.push_raw(v)?;
    create_charge(ctx, a.len())
}

/// Writes by key or appends, as `+` and `+=` do with each element of the right operand: a
/// string key is set by key (overwriting in place), anything else is pushed.
fn append_element(
    ctx: &mut Ctx,
    a: &LegacyArray,
    k: &Value,
    v: Value,
    instance_keys: bool,
) -> Result<(), RuntimeError> {
    match k {
        Value::Str(_) => {
            lookup_charge(ctx, a, k);
            if a.put(k.clone(), v)? {
                create_charge(ctx, a.len())?;
            }
            Ok(())
        }
        // Spec §3.5: a class-instance key is set under its string form by `+=`; such keys
        // only come from `+=` of arrays built with instance keys (not supported: pushed).
        _ => {
            let _ = instance_keys;
            push(ctx, a, v)
        }
    }
}

/// Reads an element value for a copy (`+`, `arrayConcat`): v1 clones it.
fn element_copy(ctx: &mut Ctx, v: &Value) -> Result<Value, RuntimeError> {
    if ctx.version.0 == 1 {
        v1_copy(ctx, v)
    } else {
        Ok(v.clone())
    }
}

/// `x + y` when one operand is a legacy array (legacy spec §3.5).
pub fn add(ctx: &mut Ctx, x: &Value, y: &Value) -> Result<Value, RuntimeError> {
    let ram = ctx.ram.clone();
    let r = LegacyArray::new(&ram)?;
    match (x, y) {
        (Value::Legacy(a), Value::Legacy(b)) => {
            ctx.charge(2 * (a.len() + b.len()) as i64)?;
            for (k, v) in a.entries().into_iter().chain(b.entries()) {
                let v = element_copy(ctx, &v)?;
                append_element(ctx, &r, &k, v, false)?;
            }
        }
        (Value::Legacy(a), _) => {
            ctx.charge(2 * a.len() as i64)?;
            for (k, v) in a.entries() {
                let v = element_copy(ctx, &v)?;
                append_element(ctx, &r, &k, v, false)?;
            }
            let y = element_copy(ctx, y)?;
            push(ctx, &r, y)?;
        }
        (_, Value::Legacy(b)) => {
            ctx.charge(2 * b.len() as i64)?;
            let x = element_copy(ctx, x)?;
            push(ctx, &r, x)?;
            for (k, v) in b.entries() {
                let v = element_copy(ctx, &v)?;
                append_element(ctx, &r, &k, v, false)?;
            }
        }
        _ => {}
    }
    Ok(Value::Legacy(r))
}

/// In-place `a += y` on a local (legacy spec §3.5): each element of a legacy `y` (string key
/// set by key, instance key under its string form, others pushed), or `y` pushed.
pub fn add_assign(ctx: &mut Ctx, a: &Rc<LegacyArray>, y: &Value) -> Result<Value, RuntimeError> {
    match y {
        Value::Legacy(b) => {
            for (k, v) in b.entries() {
                let v = element_copy(ctx, &v)?;
                append_element(ctx, a, &k, v, true)?;
            }
        }
        other => {
            let v = element_copy(ctx, other)?;
            push(ctx, a, v)?
        }
    }
    Ok(Value::Legacy(a.clone()))
}

/// Copy of a legacy array: `C(1 + 2n)`, pre-sizing, then per element a lookup, the copy of
/// its value (`depth − 1` levels, or deep when `deep`) and a creation.
pub fn clone_array(
    ctx: &mut Ctx,
    a: &LegacyArray,
    depth: i32,
    deep: bool,
    guard: usize,
) -> Result<Rc<LegacyArray>, RuntimeError> {
    if guard > MAX_NATIVE_DEPTH {
        return Err(RuntimeError::new(ErrorCode::Stackoverflow));
    }
    let entries = a.entries();
    ctx.charge(1 + 2 * entries.len() as i64)?;
    let ram = ctx.ram.clone();
    let r = LegacyArray::new(&ram)?;
    presize_charge(ctx, entries.len());
    let next = depth.wrapping_sub(1);
    for (k, v) in entries {
        lookup_charge(ctx, &r, &k);
        let v = if deep {
            v1_copy_d(ctx, &v, guard + 1)?
        } else if next != 0 {
            crate::operators::clone_value_d(ctx, &v, next, guard + 1)?
        } else {
            v
        };
        r.put(k, v)?;
        create_charge(ctx, r.len())?;
    }
    r.next.set(a.next.get());
    Ok(r)
}

/// The v1 copy `clone(v)` made when a value read from a cell is stored into another cell
/// (legacy spec §4): legacy arrays are copied deeply, sets one level, everything else is
/// shared (immutable).
pub fn v1_copy(ctx: &mut Ctx, v: &Value) -> Result<Value, RuntimeError> {
    v1_copy_d(ctx, v, 0)
}

fn v1_copy_d(ctx: &mut Ctx, v: &Value, guard: usize) -> Result<Value, RuntimeError> {
    match v {
        Value::Legacy(a) => Ok(Value::Legacy(clone_array(ctx, a, 1, true, guard)?)),
        Value::Set(_) => crate::operators::clone_value(ctx, v, 1),
        _ => Ok(v.clone()),
    }
}

/// `x in a` on a legacy array: search of the values with strict equality (`U(1)`, then
/// `C(i)` if found at position i, else `C(n)`).
pub fn contains(ctx: &mut Ctx, a: &LegacyArray, v: &Value) -> Result<bool, RuntimeError> {
    Ok(search(ctx, a, v)?.is_some())
}

/// `search(a, v)`: key of the first value strictly equal to `v`.
pub fn search(ctx: &mut Ctx, a: &LegacyArray, v: &Value) -> Result<Option<Value>, RuntimeError> {
    ctx.charge_unchecked(1);
    let entries = a.entries();
    for (i, (k, e)) in entries.iter().enumerate() {
        if crate::operators::strict_eq(ctx, v, e)? {
            ctx.charge(i as i64)?;
            return Ok(Some(k.clone()));
        }
    }
    ctx.charge(entries.len() as i64)?;
    Ok(None)
}

/// A new empty legacy array value.
pub fn empty(ctx: &mut Ctx) -> Result<Value, RuntimeError> {
    let ram = ctx.ram.clone();
    Ok(Value::Legacy(LegacyArray::new(&ram)?))
}

/// Converts a value produced for v4+ semantics into its legacy form when running v1–3: a v4
/// array becomes a legacy array (element creations charged), other values are unchanged.
pub fn from_v4(h: &mut dyn Host, v: Value) -> Result<Value, RuntimeError> {
    match v {
        Value::Array(a) if !h.ctx().v(4) => build(h.ctx(), a.to_vec()),
        other => Ok(other),
    }
}

/// A list result of a library function: a legacy array in v1–3 (with element creation
/// charges), a v4 array otherwise.
pub fn list(h: &mut dyn Host, values: Vec<Value>) -> Result<Value, RuntimeError> {
    let ctx = h.ctx();
    if ctx.v(4) {
        let ram = ctx.ram.clone();
        Ok(Value::Array(crate::value::Array::from_vec(&ram, values)?))
    } else {
        build(ctx, values)
    }
}
