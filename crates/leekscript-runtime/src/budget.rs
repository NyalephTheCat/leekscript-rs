//! Operation counting and RAM accounting (operations spec §1 and §5).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use crate::error::RuntimeError;
use crate::value::{Function, Value};

/// Default operation limit outside fights (operations §1.2).
pub const DEFAULT_OPERATIONS_LIMIT: i64 = 20_000_000;

/// The per-AI operation counter.
///
/// * [`Ops::charge`] is the *checked* charge `C(n)`: add `n`, then fail with
///   `TOO_MUCH_OPERATIONS` if the counter is `>=` the limit (the counter keeps the overflowing
///   amount).
/// * [`Ops::charge_unchecked`] is `U(n)`: add, never fail.
///
/// The counter is shared with the AI's [`Ram`] handle once linked ([`Ram::link_ops`]), so that
/// containers can bill unchecked work of their own (hash-key lookups, operations §3.5): a clone
/// of an `Ops` shares its counter and its limit.
#[derive(Debug, Clone)]
pub struct Ops {
    counter: Rc<Cell<i64>>,
    limit: Rc<Cell<i64>>,
}

impl Default for Ops {
    fn default() -> Self {
        Ops::new(DEFAULT_OPERATIONS_LIMIT)
    }
}

impl Ops {
    /// A counter at 0 with the given limit.
    pub fn new(limit: i64) -> Self {
        Ops {
            counter: Rc::new(Cell::new(0)),
            limit: Rc::new(Cell::new(limit)),
        }
    }

    /// Checked charge `C(n)`. `n` is saturated to `2^31 - 1` (the reference's `long` overload);
    /// negative charges are allowed and simply decrement before the check.
    #[inline]
    pub fn charge(&mut self, n: i64) -> Result<(), RuntimeError> {
        let n = n.min(i32::MAX as i64);
        let c = self.counter.get().wrapping_add(n);
        self.counter.set(c);
        if c >= self.limit.get() {
            return Err(RuntimeError::too_much_operations());
        }
        Ok(())
    }

    /// Unchecked charge `U(n)`: the overflow is detected by the next checked charge.
    #[inline]
    pub fn charge_unchecked(&mut self, n: i64) {
        self.counter.set(self.counter.get().wrapping_add(n));
    }

    /// The counter value (`getOperations()`).
    pub fn operations(&self) -> i64 {
        self.counter.get()
    }

    /// Sets the counter (e.g. plant awakenings restore a previous value).
    pub fn set_operations(&mut self, value: i64) {
        self.counter.set(value);
    }

    /// Resets the counter to 0 (turn start).
    pub fn reset(&mut self) {
        self.counter.set(0);
    }

    /// The limit (`getMaxOperations()`).
    pub fn limit(&self) -> i64 {
        self.limit.get()
    }

    /// Changes the limit.
    pub fn set_limit(&mut self, limit: i64) {
        self.limit.set(limit);
    }

    /// The memory locations of the counter and of the limit, for compiling backends that
    /// charge inline: both stay valid (and are the ones [`Ops::charge`] uses) as long as this
    /// `Ops` or a clone of it is alive. Reading or writing through them is only sound while no
    /// other access to the counter is in progress (the AI is single-threaded).
    pub fn raw_parts(&self) -> (*mut i64, *mut i64) {
        (self.counter.as_ptr(), self.limit.as_ptr())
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

/// A container that can hold other values (array, map, legacy array, set, object, class
/// instance), as the registry of an AI's live containers sees it ([`Ram::collect_cycles`]).
pub(crate) trait Contents {
    /// Calls `f` on every value the container holds (each one a reference it owns, map keys
    /// included); `false`, without any call, while its content is borrowed for a change.
    fn visit(&self, f: &mut dyn FnMut(&Value)) -> bool;

    /// Moves every value the container holds into `out`, leaving it empty (a class instance
    /// keeps its layout: its fields become `null`). RAM units are not touched.
    fn take_contents(&self, out: &mut Vec<Value>);
}

/// The live containers of an AI: a slot per container, given at its creation and freed by its
/// `Drop`, holding a weak handle on it (the registry never keeps a container alive).
#[derive(Default)]
struct Heap {
    slots: Vec<Option<Weak<dyn Contents>>>,
    /// Free slots, reused first.
    free: Vec<u32>,
}

impl Heap {
    fn live(&self) -> usize {
        self.slots.len() - self.free.len()
    }
}

impl std::fmt::Debug for Heap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Heap {{ live: {} }}", self.live())
    }
}

#[derive(Debug)]
struct RamState {
    used: Cell<i64>,
    limit: Cell<i64>,
    /// The operation counter of the AI (see [`Ram::link_ops`]).
    ops: RefCell<Option<Rc<Cell<i64>>>>,
    /// Next object id ([`Ram::next_object_id`]).
    objects: Cell<i64>,
    /// The AI's live containers ([`Ram::collect_cycles`]).
    heap: RefCell<Heap>,
}

/// A node of the graph [`Ram::collect_cycles`] walks.
enum Node {
    /// A registered container.
    Container(Rc<dyn Contents>),
    /// A bound method (it holds its receiver).
    Method(Rc<Function>),
}

impl Node {
    fn address(&self) -> usize {
        match self {
            Node::Container(c) => Rc::as_ptr(c) as *const u8 as usize,
            Node::Method(f) => Rc::as_ptr(f) as *const u8 as usize,
        }
    }

    fn strong(&self) -> isize {
        match self {
            Node::Container(c) => Rc::strong_count(c) as isize,
            Node::Method(f) => Rc::strong_count(f) as isize,
        }
    }

    fn visit(&self, f: &mut dyn FnMut(&Value)) -> bool {
        match self {
            Node::Container(c) => c.visit(f),
            Node::Method(m) => {
                if let Some(r) = &m.receiver {
                    f(r);
                }
                true
            }
        }
    }
}

/// A reference a node holds that may lead to another node.
enum Child {
    /// To a container (its address).
    Container(usize),
    /// To a bound method, with its strong count before this handle on it.
    Method(Rc<Function>, isize),
}

impl Child {
    fn of(v: &Value) -> Option<Child> {
        match v {
            Value::Array(_)
            | Value::Map(_)
            | Value::Legacy(_)
            | Value::Set(_)
            | Value::Object(_)
            | Value::Instance(_) => v.identity().map(Child::Container),
            Value::Function(f) if f.receiver.is_some() => {
                // The count before the clone.
                let strong = Rc::strong_count(f) as isize;
                Some(Child::Method(f.clone(), strong))
            }
            _ => None,
        }
    }
}

/// Shared RAM accounting handle of one AI.
///
/// Every container keeps a clone of the handle: allocations and growth call
/// [`Ram::alloc`] (checked), shrinking and destruction call [`Ram::free`]. The handle also
/// registers the AI's live containers, so that the ones only reference cycles keep alive can
/// be found and freed ([`Ram::collect_cycles`]).
///
// Spec §5.4 (Open): RAM of dead objects is released in the reference when the JVM garbage
// collector clears them. Policy chosen here, during a run: a container's units are released
// when its last reference is dropped (`Drop`); containers that only a reference cycle keeps
// alive keep their units (and their memory) until the AI ends, where `collect_cycles` frees
// them (the interpreter's `Ai` calls it when it is dropped). The reference also collects
// unreachable cycles when an allocation goes over the limit (operations §5.3, forced garbage
// collection); this implementation does not, so a program that keeps creating garbage cycles
// runs out of memory where the reference may not (operations spec §7, open point 7).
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
            ops: RefCell::new(None),
            objects: Cell::new(0),
            heap: RefCell::new(Heap::default()),
        }))
    }

    /// Registers a new container; returns its slot, to give back with [`Ram::unregister`]
    /// when it is dropped.
    pub(crate) fn register(&self, container: Weak<dyn Contents>) -> u32 {
        let mut heap = self.0.heap.borrow_mut();
        match heap.free.pop() {
            Some(slot) => {
                heap.slots[slot as usize] = Some(container);
                slot
            }
            None => {
                heap.slots.push(Some(container));
                (heap.slots.len() - 1) as u32
            }
        }
    }

    /// Forgets a dropped container ([`Ram::register`]).
    pub(crate) fn unregister(&self, slot: u32) {
        let gone = {
            let mut heap = self.0.heap.borrow_mut();
            let gone = heap.slots[slot as usize].take();
            heap.free.push(slot);
            gone
        };
        drop(gone);
    }

    /// Number of live containers (arrays, maps, legacy arrays, sets, objects, class
    /// instances) accounted into this handle.
    pub fn live_containers(&self) -> usize {
        self.0.heap.borrow().live()
    }

    /// Frees the containers of this handle that only reference cycles keep alive: those that
    /// no reference from outside the registered containers (a variable, a host's value, a
    /// temporary, a closure) reaches, directly or through other containers. They are emptied
    /// (a class instance's fields become `null`), which breaks the cycles; everything else is
    /// left untouched. Returns the number of containers freed.
    ///
    /// Trial deletion: a container's references from outside are its strong count minus the
    /// references the registered containers hold to it; the containers with outside
    /// references, and everything they reach, are alive. A bound method held by a container
    /// counts as part of it (it holds its receiver). A container whose content is borrowed
    /// for a change counts as reached from outside.
    ///
    /// The interpreter's `Ai` calls it when it is dropped, after emptying its static fields
    /// and its closures' captures and dropping its variables.
    pub fn collect_cycles(&self) -> usize {
        let mut nodes: Vec<Node> = self
            .0
            .heap
            .borrow()
            .slots
            .iter()
            .flatten()
            .filter_map(Weak::upgrade)
            .map(Node::Container)
            .collect();
        let mut index: HashMap<usize, usize> = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (n.address(), i))
            .collect();
        // References from outside the graph: the strong count, less the handle held here,
        // less one per reference a node holds.
        let mut outside: Vec<isize> = nodes.iter().map(|n| n.strong() - 1).collect();
        let mut i = 0;
        while i < nodes.len() {
            let mut children = Vec::new();
            let visited = nodes[i].visit(&mut |v| {
                if let Some(child) = Child::of(v) {
                    children.push(child);
                }
            });
            if !visited {
                outside[i] = isize::MAX / 2;
            }
            for child in children {
                let at = match child {
                    Child::Container(address) => index.get(&address).copied(),
                    Child::Method(f, strong) => {
                        let address = Rc::as_ptr(&f) as *const u8 as usize;
                        Some(*index.entry(address).or_insert_with(|| {
                            nodes.push(Node::Method(f));
                            outside.push(strong);
                            nodes.len() - 1
                        }))
                    }
                };
                if let Some(at) = at {
                    outside[at] -= 1;
                }
            }
            i += 1;
        }
        // Alive: reached from outside, directly or through other nodes.
        let mut alive: Vec<bool> = outside.iter().map(|&n| n > 0).collect();
        let mut stack: Vec<usize> = (0..nodes.len()).filter(|&i| alive[i]).collect();
        while let Some(i) = stack.pop() {
            nodes[i].visit(&mut |v| {
                let address = match Child::of(v) {
                    Some(Child::Container(address)) => address,
                    Some(Child::Method(f, _)) => Rc::as_ptr(&f) as *const u8 as usize,
                    None => return,
                };
                if let Some(&at) = index.get(&address)
                    && !alive[at]
                {
                    alive[at] = true;
                    stack.push(at);
                }
            });
        }
        index.clear();
        let mut freed = 0;
        let mut contents = Vec::new();
        for (node, alive) in nodes.iter().zip(&alive) {
            if let (Node::Container(c), false) = (node, alive) {
                c.take_contents(&mut contents);
                freed += 1;
            }
        }
        // The garbage is still held by `nodes`: dropping the contents only decrements, then
        // dropping `nodes` frees the emptied containers.
        drop(contents);
        drop(nodes);
        freed
    }

    /// The id of a new object of the AI (array, map, set, interval, object, class instance),
    /// in creation order from 0: the reference numbers them, and a class instance's number
    /// shows in its JSON encoding before v5.
    pub fn next_object_id(&self) -> i64 {
        let id = self.0.objects.get();
        self.0.objects.set(id + 1);
        id
    }

    /// Links the AI's operation counter, so that containers can bill their own unchecked work
    /// ([`Ram::charge_unchecked`]).
    pub fn link_ops(&self, ops: &Ops) {
        *self.0.ops.borrow_mut() = Some(ops.counter.clone());
    }

    /// Unchecked charge `U(n)` on the linked operation counter (none linked: nothing).
    pub fn charge_unchecked(&self, n: i64) {
        if let Some(c) = &*self.0.ops.borrow() {
            c.set(c.get().wrapping_add(n));
        }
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
