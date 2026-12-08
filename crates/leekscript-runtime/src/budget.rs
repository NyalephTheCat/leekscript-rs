//! Operation counting and RAM accounting (operations spec §1 and §5).

use std::cell::Cell;
use std::rc::Rc;

use crate::error::RuntimeError;

/// Default operation limit outside fights (operations §1.2).
pub const DEFAULT_OPERATIONS_LIMIT: i64 = 20_000_000;

/// The per-AI operation counter.
///
/// * [`Ops::charge`] is the *checked* charge `C(n)`: add `n`, then fail with
///   `TOO_MUCH_OPERATIONS` if the counter is `>=` the limit (the counter keeps the overflowing
///   amount).
/// * [`Ops::charge_unchecked`] is `U(n)`: add, never fail.
#[derive(Debug, Clone)]
pub struct Ops {
    counter: i64,
    limit: i64,
}

impl Default for Ops {
    fn default() -> Self {
        Ops::new(DEFAULT_OPERATIONS_LIMIT)
    }
}

impl Ops {
    /// A counter at 0 with the given limit.
    pub fn new(limit: i64) -> Self {
        Ops { counter: 0, limit }
    }

    /// Checked charge `C(n)`. `n` is saturated to `2^31 - 1` (the reference's `long` overload);
    /// negative charges are allowed and simply decrement before the check.
    pub fn charge(&mut self, n: i64) -> Result<(), RuntimeError> {
        let n = n.min(i32::MAX as i64);
        self.counter = self.counter.wrapping_add(n);
        if self.counter >= self.limit {
            return Err(RuntimeError::too_much_operations());
        }
        Ok(())
    }

    /// Unchecked charge `U(n)`: the overflow is detected by the next checked charge.
    pub fn charge_unchecked(&mut self, n: i64) {
        self.counter = self.counter.wrapping_add(n);
    }

    /// The counter value (`getOperations()`).
    pub fn operations(&self) -> i64 {
        self.counter
    }

    /// Sets the counter (e.g. plant awakenings restore a previous value).
    pub fn set_operations(&mut self, value: i64) {
        self.counter = value;
    }

    /// Resets the counter to 0 (turn start).
    pub fn reset(&mut self) {
        self.counter = 0;
    }

    /// The limit (`getMaxOperations()`).
    pub fn limit(&self) -> i64 {
        self.limit
    }

    /// Changes the limit.
    pub fn set_limit(&mut self, limit: i64) {
        self.limit = limit;
    }
}

/// Default RAM limit in 8-byte units (operations §5.1).
pub const DEFAULT_RAM_LIMIT: i64 = 12_500_000;

/// RAM units of an empty array, plus 1 per element.
pub const RAM_ARRAY_BASE: i64 = 11;
/// RAM units of an empty map, plus [`RAM_MAP_ENTRY`] per entry.
pub const RAM_MAP_BASE: i64 = 15;
/// RAM units per map entry.
pub const RAM_MAP_ENTRY: i64 = 2;
/// RAM units of an empty set, plus 1 per element.
pub const RAM_SET_BASE: i64 = 18;
/// RAM units of an empty anonymous object, plus [`RAM_OBJECT_FIELD`] per field.
pub const RAM_OBJECT_BASE: i64 = 18;
/// RAM units per anonymous-object field.
pub const RAM_OBJECT_FIELD: i64 = 2;
/// RAM units of a class instance, plus [`RAM_INSTANCE_FIELD`] per declared field.
pub const RAM_INSTANCE_BASE: i64 = 9;
/// RAM units per class-instance field.
pub const RAM_INSTANCE_FIELD: i64 = 2;

#[derive(Debug)]
struct RamState {
    used: Cell<i64>,
    limit: Cell<i64>,
}

/// Shared RAM accounting handle of one AI.
///
/// Every container keeps a clone of the handle: allocations and growth call
/// [`Ram::alloc`] (checked), shrinking and destruction call [`Ram::free`].
///
// Spec §5.4 (Open): RAM of dead objects is released in the reference when the JVM garbage
// collector clears them. Policy chosen here: a container's units are released when its last
// reference is dropped (`Drop`); reference cycles are never released.
#[derive(Debug, Clone)]
pub struct Ram(Rc<RamState>);

impl Default for Ram {
    fn default() -> Self {
        Ram::new(DEFAULT_RAM_LIMIT)
    }
}

impl Ram {
    /// A fresh accounting handle with the given limit (in 8-byte units).
    pub fn new(limit: i64) -> Self {
        Ram(Rc::new(RamState {
            used: Cell::new(0),
            limit: Cell::new(limit),
        }))
    }

    /// An effectively unlimited handle (tests, constant folding).
    pub fn unlimited() -> Self {
        Ram::new(i64::MAX / 4)
    }

    /// Increases the used total by `units` and checks the limit: strictly over the limit raises
    /// `OUT_OF_MEMORY`, preceded by the warning line `[RAM error] RAM used: N`.
    pub fn alloc(&self, units: i64) -> Result<(), RuntimeError> {
        let used = self.0.used.get().saturating_add(units);
        self.0.used.set(used);
        if units > 0 && used > self.0.limit.get() {
            return Err(RuntimeError::out_of_memory(Some(format!(
                "[RAM error] RAM used: {used}"
            ))));
        }
        Ok(())
    }

    /// Decreases the used total (never checked).
    pub fn free(&self, units: i64) {
        self.0.used.set(self.0.used.get() - units);
    }

    /// Used units.
    pub fn used(&self) -> i64 {
        self.0.used.get()
    }

    /// Limit in units.
    pub fn limit(&self) -> i64 {
        self.0.limit.get()
    }

    /// Changes the limit.
    pub fn set_limit(&self, limit: i64) {
        self.0.limit.set(limit);
    }

    /// Whether two handles account into the same AI.
    pub fn same(&self, other: &Ram) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}
