//! The tree-walking interpreter over [`crate::ir`].

pub mod backend;

use std::cell::RefCell;
use std::rc::Rc;

use leekscript_runtime::access::{self, MapCursor, SetCursor};
use leekscript_runtime::convert::{self, longint, real, to_big, truthy};
use leekscript_runtime::legacy::{self, LegacyArray};
use leekscript_runtime::operators::{self, BitOp};
use leekscript_runtime::render;
use leekscript_runtime::stdlib::{self, FnDef, Receiver};
use leekscript_runtime::value::{BuiltinClass, FieldDecl, FunctionName};
use leekscript_runtime::{
    Array, Bounds, ClassDef, Ctx, ErrorCode, Function, Host, Instance, Interval, LStr, Map, Object,
    RuntimeError, Set, Value, Visibility, log_error,
};

use crate::host::{HostFunctions, HostVm};
use crate::ir::*;
use leekscript_host::FnId;

/// A shared mutable cell (captured variable).
pub(crate) type Cell = Rc<RefCell<Value>>;

type R<T> = Result<T, RuntimeError>;

/// A frame slot: a plain value, a cell for captured variables, or (v1 `@` parameter bound
/// to a legacy-array element) the element itself.
#[derive(Clone)]
enum Slot {
    Val(Value),
    Cell(Cell),
    Elem(Rc<(Rc<LegacyArray>, Value)>),
}

impl Slot {
    /// The slot's value (a plain one read inline, the others out of line).
    #[inline(always)]
    fn get(&self) -> Value {
        match self {
            Slot::Val(v) => v.clone(),
            _ => self.get_shared(),
        }
    }

    /// [`Slot::get`] of a cell or an element.
    #[inline(never)]
    fn get_shared(&self) -> Value {
        match self {
            Slot::Val(v) => v.clone(),
            Slot::Cell(c) => c.borrow().clone(),
            Slot::Elem(e) => e.0.get(&e.1).unwrap_or_default(),
        }
    }
}

/// The cell of a v1 argument (legacy spec §4.2): a variable's cell or an array element.
#[derive(Clone)]
pub(crate) enum CellRef {
    Cell(Cell),
    Elem(Rc<LegacyArray>, Value),
    /// A cell that cannot be aliased (a global, a missing element): copies still apply.
    Detached,
}

/// An activation record.
pub(crate) struct Frame {
    slots: Vec<Slot>,
    env: Rc<Vec<Cell>>,
    this: Value,
    class: Option<ClassIdx>,
}

impl Frame {
    fn new(slots: usize, env: Rc<Vec<Cell>>, this: Value, class: Option<ClassIdx>) -> Frame {
        Frame {
            slots: vec![Slot::Val(Value::Null); slots.max(1)],
            env,
            this,
            class,
        }
    }
}

/// Control flow out of a statement.
enum Flow {
    Normal,
    Break,
    Continue,
    Return(Value),
}

/// Interpreter-owned payload of function values.
pub(crate) enum FnPayload {
    /// A user function or closure.
    Closure {
        func: FuncIdx,
        env: Rc<Vec<Cell>>,
        /// `this` of a closure created in a method (a cell: emptied when the AI ends, see
        /// [`VmState::closures`]).
        this: RefCell<Value>,
        class: Option<ClassIdx>,
    },
    /// A method bound to the receiver stored in [`Function::receiver`].
    Bound {
        class: ClassIdx,
        name: String,
        checked: Checked,
    },
    /// `C.m`: an instance method whose first argument is the receiver.
    Unbound {
        class: ClassIdx,
        name: String,
        checked: Checked,
    },
    /// `C.m` on a static method.
    Static {
        class: ClassIdx,
        name: String,
        checked: Checked,
    },
    /// A host function used as a value.
    Host(Rc<HostFn>),
}

/// v5 method values read from outside their class: `Some(from)` checks, at each call, the
/// rights of the reading class `from` on the overload chosen; `None` does not check.
pub(crate) type Checked = Option<Option<ClassIdx>>;

/// Class payload: the user class index.
struct ClassPayload(ClassIdx);

/// Interpreter state that outlives a run: the runtime context, globals, class values,
/// function-value identities and call bookkeeping. A persistent AI keeps it between turns.
pub(crate) struct VmState {
    /// The runtime context (operations, RAM, log, RNG…).
    pub(crate) ctx: Ctx,
    globals: Vec<Value>,
    globals_init: Vec<bool>,
    classes: Vec<Rc<ClassDef>>,
    named: Vec<Option<Value>>,
    depth: usize,
    max_depth: usize,
    /// Calls on the stack that the reference makes by reflection (dynamic dispatch, `o[k](…)`,
    /// `string()` methods): a stack overflow under one of them is an `UNKNOWN_ERROR`.
    reflective: usize,
    next_fn_id: u64,
    /// The pending method call was resolved statically (v5 built-in method).
    static_method: bool,
    /// Code currently running is a constructor body.
    in_ctor: bool,
    /// The lowest stack address a call may start at without asking [`stacker`] for more
    /// native stack (the current stack segment's limit plus [`STACK_RED_ZONE`]; `usize::MAX`
    /// when unknown).
    stack_fast: usize,
    /// The next invoked body is a constructor.
    pending_ctor: bool,
    /// Suppresses v5 content checks for the current store.
    skip_content: bool,
    /// Function values of library functions (identity).
    system_values: std::collections::HashMap<&'static str, Value>,
    /// Function values of host functions (identity).
    host_values: std::collections::HashMap<FnId, Value>,
    /// Static and unbound method values (identity).
    method_values: std::collections::HashMap<(ClassIdx, String, u8, Checked), Value>,
    /// Versions 1–3 (legacy arrays and library).
    legacy: bool,
    /// v1: cells of the pending call's arguments (for `@` parameters).
    arg_refs: Vec<Option<CellRef>>,
    /// v1: the last returned value was a cell.
    ret_cell: bool,
    /// v1: the `return` being executed returns a cell.
    ret_cell_pending: bool,
    /// Version 1 (cell model).
    v1: bool,
    /// Static initialisation done.
    pub(crate) initialised: bool,
    /// Current position (file, line) of each running LeekScript frame, outermost first.
    lines: Vec<(u32, u32)>,
    /// The trace at the point a fatal error was raised (taken by the outcome).
    pub(crate) error_trace: Option<String>,
    /// Value-temporary and walk buffers of compiled bodies, reused between calls.
    #[allow(clippy::type_complexity)]
    temp_pool: Vec<Vec<Value>>,
    /// Walk buffers of compiled bodies, reused between calls.
    iter_pool: Vec<Vec<(ForIter, Value)>>,
    /// The environment of functions that capture nothing, shared (no allocation per call).
    no_env: Rc<Vec<Cell>>,
    /// Slot buffers of finished frames, reused by the next calls.
    slot_pool: Vec<Vec<Slot>>,
    /// Argument buffers of finished calls, reused by the next calls.
    arg_pool: Vec<Vec<Value>>,
    /// Field reads of the interpreter, by node address (direct-mapped): the node, the
    /// instance's class (the class of a static field), the reading class and the field's
    /// layout index (the declaring class and index of a static field).
    member_cache: Vec<Option<MemberEntry>>,
    /// [`Vm::field_slot`] results: class, declaring class, index there, layout index.
    field_cache: Vec<Option<(ClassIdx, ClassIdx, usize, usize)>>,
    /// [`Vm::find_method`] results: class, argument count, static, declaring class and the
    /// method's index there.
    method_cache: Vec<Option<MethodEntry>>,
    /// The operation profile being taken (profiling on; interpreted bodies only).
    pub(crate) prof: Option<Box<crate::profile::Profiler>>,
    /// The closures created that capture variables or `this` (weak: they do not keep a
    /// closure alive). Their captures are emptied when the AI ends (`Drop`), so that a closure
    /// that captures itself, or a container that holds it, is freed.
    closures: Vec<std::rc::Weak<FnPayload>>,
    /// Length of [`VmState::closures`] at which its dead entries are dropped next.
    closures_sweep: usize,
}

/// Smallest [`VmState::closures_sweep`].
const CLOSURES_SWEEP: usize = 64;

/// An entry of [`VmState::method_cache`]: class, argument count, static, declaring class,
/// the method's index there, and the address and length of the name searched.
type MethodEntry = (ClassIdx, usize, bool, ClassIdx, usize, usize, usize);

/// Entries of [`VmState::method_cache`].
const METHOD_CACHE: usize = 256;

/// An entry of [`VmState::member_cache`].
type MemberEntry = (usize, ClassIdx, Option<ClassIdx>, usize, usize);

/// Entries of [`VmState::member_cache`].
const MEMBER_CACHE: usize = 1024;

/// Entries of [`VmState::field_cache`].
const FIELD_CACHE: usize = 256;

impl VmState {
    /// Fresh state for a lowered program.
    pub(crate) fn new(prog: &Program, ctx: Ctx, max_depth: usize) -> Self {
        let legacy = !ctx.v(4);
        let v1 = ctx.version.0 == 1;
        VmState {
            ctx,
            globals: if prog.global_defaults.len() == prog.globals {
                prog.global_defaults.clone()
            } else {
                vec![Value::Null; prog.globals]
            },
            globals_init: vec![false; prog.globals],
            classes: Vec::new(),
            named: vec![None; prog.funcs.len()],
            depth: 0,
            max_depth,
            reflective: 0,
            next_fn_id: 1,
            static_method: false,
            in_ctor: false,
            stack_fast: usize::MAX,
            pending_ctor: false,
            skip_content: false,
            system_values: std::collections::HashMap::new(),
            host_values: std::collections::HashMap::new(),
            method_values: std::collections::HashMap::new(),
            legacy,
            arg_refs: Vec::new(),
            ret_cell: false,
            ret_cell_pending: false,
            v1,
            initialised: false,
            lines: Vec::new(),
            error_trace: None,
            temp_pool: Vec::new(),
            iter_pool: Vec::new(),
            no_env: Rc::new(Vec::new()),
            slot_pool: Vec::new(),
            arg_pool: Vec::new(),
            member_cache: vec![None; MEMBER_CACHE],
            field_cache: vec![None; FIELD_CACHE],
            method_cache: vec![None; METHOD_CACHE],
            prof: None,
            closures: Vec::new(),
            closures_sweep: CLOSURES_SWEEP,
        }
    }

    /// Keeps a weak handle on a new closure that captures something
    /// ([`VmState::closures`]); the handles of dead closures are dropped whenever the list has
    /// doubled.
    fn track_closure(&mut self, closure: &Rc<FnPayload>) {
        if self.closures.len() >= self.closures_sweep {
            self.closures.retain(|c| c.strong_count() > 0);
            self.closures_sweep = (2 * self.closures.len()).max(CLOSURES_SWEEP);
        }
        self.closures.push(Rc::downgrade(closure));
    }

    /// Clears the call bookkeeping left by an execution that ended with an error.
    pub(crate) fn reset_calls(&mut self) {
        self.depth = 0;
        self.static_method = false;
        self.in_ctor = false;
        self.pending_ctor = false;
        self.skip_content = false;
        self.arg_refs.clear();
        self.ret_cell = false;
        self.ret_cell_pending = false;
        self.lines.clear();
        self.stack_fast = stack_fast_floor();
    }

    /// The value of a named user function (identity kept across turns).
    pub(crate) fn named(&self, i: FuncIdx) -> Option<&Value> {
        self.named.get(i)?.as_ref()
    }
}

impl Drop for VmState {
    /// The AI ends: its static fields and its closures' captures (cells and `this`) are
    /// emptied — a static field may hold an instance of its class, a closure may capture
    /// itself or a container holding it — so that, once the AI's variables are dropped too,
    /// what is left of its memory is held by containers only, which
    /// [`leekscript_runtime::Ram::collect_cycles`] frees (`Ai`'s drop,
    /// NyalephTheCat/leekwars-generator#3). Closures do not run without their AI, so a host
    /// keeping one loses nothing; a container the host keeps is left as it is.
    fn drop(&mut self) {
        let mut dead = Vec::new();
        for c in &self.classes {
            if let Ok(mut statics) = c.statics.try_borrow_mut() {
                // In place: compiled code reads static fields by index.
                dead.extend(statics.iter_mut().map(std::mem::take));
            }
        }
        for closure in std::mem::take(&mut self.closures) {
            if let Some(closure) = closure.upgrade()
                && let FnPayload::Closure { env, this, .. } = &*closure
            {
                for cell in env.iter() {
                    if let Ok(mut v) = cell.try_borrow_mut() {
                        dead.push(std::mem::take(&mut *v));
                    }
                }
                if let Ok(mut this) = this.try_borrow_mut() {
                    dead.push(std::mem::take(&mut *this));
                }
            }
        }
    }
}

/// The interpreter: a program, its state and (during a host-enabled run) the host.
pub(crate) struct Vm<'p, 'h> {
    prog: &'p Program,
    /// A compiling backend running function bodies in place of the interpreter.
    backend: Option<&'p dyn backend::Backend>,
    s: &'h mut VmState,
    host: Option<&'h mut (dyn HostFunctions + 'h)>,
}

/// The name of a member place `o.name` (the key of any other place, as a string).
fn member_name<'a>(p: &'a Place, k: &Value) -> std::borrow::Cow<'a, str> {
    match (p, k) {
        (Place::Member(_, n), _) => std::borrow::Cow::Borrowed(n.as_str()),
        (_, Value::Str(s)) => std::borrow::Cow::Owned(s.to_string_lossy()),
        _ => std::borrow::Cow::Borrowed(""),
    }
}

/// Drops `v`, without a call for a scalar (null, boolean, integer, real: nothing to drop).
/// The values of the hot paths are mostly scalars, and the out-of-line drop of a `Value`
/// (a jump on its kind) is then pure overhead; an instance or an array only has its count
/// decremented inline (freed out of line).
#[inline(always)]
pub(crate) fn discard(v: Value) {
    match v {
        Value::Null | Value::Bool(_) | Value::Int(_) | Value::Real(_) => std::mem::forget(v),
        Value::Instance(i) => drop(i),
        Value::Array(a) => drop(a),
        _ => drop(v),
    }
}

/// Stores `new` into `slot`, dropping its previous content (without a call for a scalar).
#[inline(always)]
fn set_slot(slot: &mut Slot, new: Slot) {
    match std::mem::replace(slot, new) {
        Slot::Val(v) => discard(v),
        other => drop(other),
    }
}

/// Drops the values of `slots` and empties it. They are dropped last first: nothing runs
/// between these drops (dropping a value only gives its RAM back), so the order is not
/// observable.
#[inline]
fn clear_slots(slots: &mut Vec<Slot>) {
    while let Some(s) = slots.pop() {
        match s {
            Slot::Val(v) => discard(v),
            other => drop(other),
        }
    }
}

/// Native stack a call needs before it runs a body (else [`stacker`] grows the stack).
const STACK_RED_ZONE: usize = 256 * 1024;

/// Size of the native stack segments [`stacker`] adds.
const STACK_GROWTH: usize = 4 * 1024 * 1024;

/// An address on the native stack of the running function (approximately its stack pointer).
#[inline(always)]
fn stack_address() -> usize {
    let probe = 0u8;
    std::ptr::addr_of!(probe) as usize
}

/// [`VmState::stack_fast`] for the current stack segment.
fn stack_fast_floor() -> usize {
    match stacker::remaining_stack() {
        Some(left) => stack_address()
            .saturating_sub(left)
            .saturating_add(STACK_RED_ZONE),
        None => usize::MAX,
    }
}

/// Most buffers kept in each pool of [`VmState`].
const POOL_MAX: usize = 256;

/// Conversion site of `as` ([`Vm::convert_at`]).
const CAST_SITE: i64 = -1;

/// A conversion refused by the reference's own checks (v5 null to a number, typed contents):
/// a LeekScript error.
fn leek_cast(from: &Value, to: &str) -> RuntimeError {
    RuntimeError::with_params(
        ErrorCode::ImpossibleCast,
        vec![from.type_name(), to.to_string()],
    )
}

/// Whether a conversion is to a container type (`Array`, `Map`, `Set`).
fn is_container(c: &Conv) -> bool {
    matches!(c, Conv::Array(..) | Conv::Map(..) | Conv::Set(..))
}

/// A failed typed conversion: a Java `ClassCastException` in the reference.
fn fatal_cast(from: &Value, to: &str) -> RuntimeError {
    RuntimeError::host(
        ErrorCode::ImpossibleCast,
        vec![from.type_name(), to.to_string()],
    )
}

impl<'p, 'h> Vm<'p, 'h> {
    /// A VM over a program and its state, with the host functions' implementation (and the
    /// backend's compiled bodies unless a profile is being taken).
    pub(crate) fn new(
        prog: &'p Program,
        backend: Option<&'p dyn backend::Backend>,
        s: &'h mut VmState,
        host: Option<&'h mut (dyn HostFunctions + 'h)>,
    ) -> Self {
        // A profile is taken by the interpreter only: compiled bodies are not run then.
        let backend = if s.prof.is_some() { None } else { backend };
        Vm {
            prog,
            backend,
            s,
            host,
        }
    }

    /// Runs `f` (a call's body) with at least [`STACK_RED_ZONE`] of native stack: deep
    /// LeekScript recursion grows the native stack on demand (bounded by the `max_depth`
    /// limit, after which `STACKOVERFLOW` is raised). Only an address comparison while the
    /// current segment has room.
    #[inline(always)]
    fn with_stack<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        if stack_address() >= self.s.stack_fast {
            f(self)
        } else {
            self.grow_stack(f)
        }
    }

    #[cold]
    #[inline(never)]
    fn grow_stack<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        stacker::maybe_grow(STACK_RED_ZONE, STACK_GROWTH, || {
            // Possibly on a new segment: its own limit while `f` runs.
            let saved = std::mem::replace(&mut self.s.stack_fast, stack_fast_floor());
            let r = f(self);
            self.s.stack_fast = saved;
            r
        })
    }

    /// A frame of `slots` null slots, its buffer taken from the pool.
    #[inline]
    fn new_frame(
        &mut self,
        slots: usize,
        env: Rc<Vec<Cell>>,
        this: Value,
        class: Option<ClassIdx>,
    ) -> Frame {
        let mut buf = self.s.slot_pool.pop().unwrap_or_default();
        // Built in place (`resize` would clone a null slot through the slot's clone).
        let n = slots.max(1);
        buf.extend(std::iter::repeat_with(|| Slot::Val(Value::Null)).take(n));
        Frame {
            slots: buf,
            env,
            this,
            class,
        }
    }

    /// A frame of `slots` null slots for a compiled body (none: no buffer).
    #[inline]
    fn compiled_frame(
        &mut self,
        slots: usize,
        env: Rc<Vec<Cell>>,
        this: Value,
        class: Option<ClassIdx>,
    ) -> Frame {
        let mut buf = if slots == 0 {
            Vec::new()
        } else {
            self.s.slot_pool.pop().unwrap_or_default()
        };
        buf.extend(std::iter::repeat_with(|| Slot::Val(Value::Null)).take(slots));
        Frame {
            slots: buf,
            env,
            this,
            class,
        }
    }

    /// Drops a frame as dropping it would (its slots, then its environment and `this`),
    /// keeping its slot buffer for the next frames.
    #[inline]
    fn free_frame(&mut self, frame: Frame) {
        let Frame {
            mut slots,
            env,
            this,
            ..
        } = frame;
        clear_slots(&mut slots);
        if slots.capacity() == 0 {
            // Nothing allocated: nothing to free.
            std::mem::forget(slots);
        } else if self.s.slot_pool.len() < POOL_MAX {
            self.s.slot_pool.push(slots);
        }
        drop(env);
        discard(this);
    }

    /// An empty argument buffer for `n` arguments, taken from the pool.
    #[inline]
    pub(crate) fn arg_buffer(&mut self, n: usize) -> Vec<Value> {
        match self.s.arg_pool.pop() {
            Some(mut v) => {
                v.reserve(n);
                v
            }
            None => Vec::with_capacity(n),
        }
    }

    /// Drops the arguments left in `args` (last first, as [`clear_slots`]) and keeps the
    /// buffer for the next calls.
    #[inline]
    fn recycle_args(&mut self, mut args: Vec<Value>) {
        while let Some(v) = args.pop() {
            discard(v);
        }
        if args.capacity() != 0 && args.capacity() <= 64 && self.s.arg_pool.len() < POOL_MAX {
            self.s.arg_pool.push(args);
        }
    }

    // -----------------------------------------------------------------------------------------
    // Classes and static initialisation

    /// Builds the class values and runs the static initialisation (semantics §6.7).
    pub fn init_classes(&mut self) -> R<()> {
        for (i, c) in self.prog.classes.iter().enumerate() {
            let parent = c.parent.and_then(|p| self.s.classes.get(p).cloned());
            let decl = |f: &FieldDef| FieldDecl {
                name: Rc::from(f.name.as_str()),
                visibility: f.visibility,
                is_final: f.is_final,
            };
            let mut methods: Vec<Rc<str>> = Vec::new();
            for m in &c.methods {
                if !methods.iter().any(|x| **x == *m.name) {
                    methods.push(Rc::from(m.name.as_str()));
                }
            }
            let mut static_methods: Vec<Rc<str>> = Vec::new();
            for m in &c.static_methods {
                if !static_methods.iter().any(|x| **x == *m.name) {
                    static_methods.push(Rc::from(m.name.as_str()));
                }
            }
            let statics = c
                .static_fields
                .iter()
                .map(|f| f.constant.clone().unwrap_or(Value::Null))
                .collect();
            let def = ClassDef {
                name: Rc::from(c.name.as_str()),
                parent,
                builtin: None,
                fields: c.fields.iter().map(decl).collect(),
                static_fields: c.static_fields.iter().map(decl).collect(),
                statics: RefCell::new(statics),
                methods,
                static_methods,
                payload: Some(Rc::new(ClassPayload(i))),
            };
            self.s.classes.push(Rc::new(def));
        }
        // Phase 2: static initialisers in order.
        for (i, c) in self.prog.classes.iter().enumerate() {
            for (j, f) in c.static_fields.iter().enumerate() {
                self.s.ctx.charge(1)?;
                if f.constant.is_some() {
                    continue;
                }
                let v = match &f.init {
                    Some(e) => {
                        let mut frame = Frame::new(0, self.s.no_env.clone(), Value::Null, Some(i));
                        let v = self.eval(e, &mut frame)?;
                        self.convert(v, &f.init_conv)?
                    }
                    None => {
                        if self.s.ctx.v(5) {
                            self.type_default(&f.conv, false)?
                        } else {
                            f.default.clone()
                        }
                    }
                };
                self.s.classes[i].statics.borrow_mut()[j] = v;
            }
        }
        Ok(())
    }

    fn class_idx(def: &ClassDef) -> Option<ClassIdx> {
        def.payload
            .as_ref()
            .and_then(|p| p.downcast_ref::<ClassPayload>())
            .map(|p| p.0)
    }

    /// [`Vm::chain`] without allocation.
    fn chain_iter(&self, c: ClassIdx) -> impl Iterator<Item = ClassIdx> + use<'p> {
        let classes: &'p [Class] = &self.prog.classes;
        let mut next = Some(c);
        let mut yielded = 0usize;
        std::iter::from_fn(move || {
            let cur = next?;
            yielded += 1;
            next = classes[cur].parent.filter(|&p| {
                // Stop before a class already walked (a cycle).
                let mut k = c;
                for _ in 0..yielded {
                    if k == p {
                        return false;
                    }
                    match classes[k].parent {
                        Some(q) => k = q,
                        None => break,
                    }
                }
                true
            });
            Some(cur)
        })
    }

    /// The class chain from `c` up (most derived first).
    fn chain(&self, c: ClassIdx) -> Vec<ClassIdx> {
        let mut out = vec![c];
        let mut cur = c;
        while let Some(p) = self.prog.classes[cur].parent {
            if out.contains(&p) {
                break;
            }
            out.push(p);
            cur = p;
        }
        out
    }

    fn find_method(
        &mut self,
        class: ClassIdx,
        name: &str,
        n: usize,
        is_static: bool,
    ) -> Option<(ClassIdx, &'p MethodDef)> {
        self.find_method_in(class, name, n, is_static, false)
    }

    /// [`Vm::find_method`]; `stable`: `name` is a string of the program (a call site's),
    /// alive and unchanged for the whole run, so that the cache can recognise it by address.
    fn find_method_in(
        &mut self,
        class: ClassIdx,
        name: &str,
        n: usize,
        is_static: bool,
        stable: bool,
    ) -> Option<(ClassIdx, &'p MethodDef)> {
        let (c, i) = self.find_method_at(class, name, n, is_static, stable)?;
        let prog: &'p Program = self.prog;
        let list = if is_static {
            &prog.classes[c].static_methods
        } else {
            &prog.classes[c].methods
        };
        Some((c, &list[i]))
    }

    /// [`Vm::find_method_in`]: the declaring class and the method's index in its list.
    fn find_method_at(
        &mut self,
        class: ClassIdx,
        name: &str,
        n: usize,
        is_static: bool,
        stable: bool,
    ) -> Option<(ClassIdx, usize)> {
        let prog: &'p Program = self.prog;
        let list = |c: ClassIdx| -> &'p [MethodDef] {
            if is_static {
                &prog.classes[c].static_methods
            } else {
                &prog.classes[c].methods
            }
        };
        // A small cache by class, name, count and kind: an entry is used only for the same
        // name (compared, or for a string of the program the same string: an entry records
        // the address of the name only when it is one), whose search would find the method
        // again.
        let at = ((name.as_ptr() as usize >> 3)
            ^ name.len().wrapping_mul(0x9E37)
            ^ class.wrapping_mul(0x85EB)
            ^ n.wrapping_mul(0xC2B2)
            ^ usize::from(is_static))
            % METHOD_CACHE;
        if let Some((cc, cn, cs, c, i, np, nl)) = self.s.method_cache[at]
            && cc == class
            && cn == n
            && cs == is_static
            && if stable {
                np == name.as_ptr() as usize && nl == name.len()
            } else {
                list(c)[i].name == name
            }
        {
            return Some((c, i));
        }
        for c in self.chain_iter(class) {
            if let Some(i) = list(c)
                .iter()
                .position(|m| m.name == name && m.min <= n && n <= m.max)
            {
                self.s.method_cache[at] = Some((
                    class,
                    n,
                    is_static,
                    c,
                    i,
                    if stable { name.as_ptr() as usize } else { 0 },
                    name.len(),
                ));
                return Some((c, i));
            }
        }
        None
    }

    fn has_method(&self, class: ClassIdx, name: &str, is_static: bool) -> bool {
        self.chain_iter(class).any(|c| {
            let list = if is_static {
                &self.prog.classes[c].static_methods
            } else {
                &self.prog.classes[c].methods
            };
            list.iter().any(|m| m.name == name)
        })
    }

    /// Bound-method dispatch: exact arity, else closest lower, else closest higher.
    fn find_method_loose(
        &mut self,
        class: ClassIdx,
        name: &str,
        n: usize,
        is_static: bool,
    ) -> Option<(ClassIdx, &'p MethodDef)> {
        if let Some(m) = self.find_method(class, name, n, is_static) {
            return Some(m);
        }
        for k in (0..n).rev() {
            if let Some(m) = self.find_method(class, name, k, is_static) {
                return Some(m);
            }
        }
        for k in n + 1..n + 32 {
            if let Some(m) = self.find_method(class, name, k, is_static) {
                return Some(m);
            }
        }
        None
    }

    fn static_field(&self, class: ClassIdx, name: &str) -> Option<(ClassIdx, usize)> {
        for c in self.chain_iter(class) {
            if let Some(j) = self.prog.classes[c]
                .static_fields
                .iter()
                .position(|f| f.name == name)
            {
                return Some((c, j));
            }
        }
        None
    }

    // -----------------------------------------------------------------------------------------
    // Conversions

    /// Fresh default value of a typed slot without initialiser.
    fn type_default(&mut self, conv: &Conv, local: bool) -> R<Value> {
        // Legacy spec §4.6: a typed v1 variable without initialiser holds null.
        if local && self.s.v1 {
            return Ok(Value::Null);
        }
        let ram = self.s.ctx.ram.clone();
        Ok(match conv {
            Conv::Int(false) => Value::Int(0),
            Conv::Real(false) => Value::Real(0.0),
            Conv::Bool(false) => Value::Bool(false),
            Conv::Str(false) => Value::from(""),
            Conv::Big(false) => leekscript_runtime::bigops::make(&mut self.s.ctx, 0.into())?,
            Conv::Array(false, _) if self.s.legacy => Value::Legacy(LegacyArray::new(&ram)?),
            Conv::Array(false, _) => Value::Array(Array::new(&ram)?),
            Conv::Map(false, ..) => Value::Map(Map::new(&ram)?),
            Conv::Set(false, _) => Value::Set(Set::new(&ram)?),
            _ => Value::Null,
        })
    }

    /// Typed-slot conversion (semantics §3.7).
    #[inline]
    pub(crate) fn convert(&mut self, v: Value, conv: &Conv) -> R<Value> {
        self.convert_at(v, conv, 0)
    }

    /// [`Vm::convert`] at a conversion site: `site` is the parameter index of a call
    /// argument, [`CAST_SITE`] for `as`, 0 elsewhere. It is reported by the error logged
    /// before a container conversion fails (semantics §3.7).
    ///
    /// The values already of the type (and anything untyped) are kept inline; the others
    /// are converted by [`Vm::convert_other`].
    #[inline]
    pub(crate) fn convert_at(&mut self, v: Value, conv: &Conv, site: i64) -> R<Value> {
        match (conv, &v) {
            (Conv::None, _)
            | (Conv::Int(_), Value::Int(_))
            | (Conv::Real(_), Value::Real(_))
            | (Conv::Bool(_), Value::Bool(_))
            | (Conv::Str(_), Value::Str(_))
            | (Conv::Object(_), Value::Object(_) | Value::Instance(_))
            | (Conv::Function(_), Value::Function(_)) => Ok(v),
            _ => self.convert_other(v, conv, site),
        }
    }

    /// [`Vm::convert_at`] in general.
    #[inline(never)]
    fn convert_other(&mut self, v: Value, conv: &Conv, site: i64) -> R<Value> {
        let v5 = self.s.ctx.v(5);
        Ok(match conv {
            Conv::None => v,
            Conv::Int(nullable) => match v {
                Value::Int(_) => v,
                Value::Null if *nullable => v,
                Value::Null if v5 => return Err(leek_cast(&v, "integer")),
                Value::Real(r) => Value::Int(convert::trunc(r)),
                other => Value::Int(longint(&mut self.s.ctx, &other)?),
            },
            Conv::Real(nullable) => match v {
                Value::Real(_) => v,
                Value::Null if *nullable => v,
                Value::Null if v5 => return Err(leek_cast(&v, "real")),
                Value::Int(i) => Value::Real(i as f64),
                other => Value::Real(real(&mut self.s.ctx, &other)?),
            },
            Conv::Bool(nullable) => match v {
                Value::Bool(_) => v,
                Value::Null if *nullable => v,
                other => Value::Bool(truthy(&other)),
            },
            Conv::Big(nullable) => match v {
                Value::Big(_) => v,
                Value::Null if *nullable => v,
                other => {
                    let b = to_big(&mut self.s.ctx, &other)?;
                    let ram = self.s.ctx.ram.clone();
                    Value::big(&ram, b)?
                }
            },
            Conv::Str(_) => match v {
                Value::Str(_) | Value::Null => v,
                other => return Err(fatal_cast(&other, "string")),
            },
            Conv::Array(nullable, _) | Conv::Map(nullable, ..) | Conv::Set(nullable, _) => match &v
            {
                // Oracle: `null` fails a non-nullable container conversion as any other
                // value of another kind.
                Value::Null if *nullable => v,
                Value::Legacy(_) if matches!(conv, Conv::Array(..)) => v,
                Value::Array(_) if matches!(conv, Conv::Array(..)) => {
                    if v5 {
                        self.check_content(&v, conv)?;
                    }
                    v
                }
                Value::Map(_) if matches!(conv, Conv::Map(..)) => {
                    if v5 {
                        self.check_content(&v, conv)?;
                    }
                    v
                }
                Value::Set(_) if matches!(conv, Conv::Set(..)) => {
                    if v5 {
                        self.check_content(&v, conv)?;
                    }
                    v
                }
                other => return self.container_cast_failed(other, conv, site),
            },
            Conv::Interval(_) => match v {
                Value::Interval(_) | Value::Null => v,
                // Oracle: the reference's class name.
                other => {
                    return Err(fatal_cast(
                        &other,
                        "leekscript.runner.values.IntervalLeekValue",
                    ));
                }
            },
            Conv::Object(_) => match v {
                Value::Object(_) | Value::Instance(_) | Value::Null => v,
                other => return Err(fatal_cast(&other, "Object")),
            },
            Conv::Function(_) => match v {
                Value::Function(_) | Value::Class(_) | Value::Null => v,
                other => return Err(fatal_cast(&other, "Function")),
            },
            Conv::ClassValue(_) => match v {
                Value::Class(_) | Value::Null => v,
                other => {
                    return Err(fatal_cast(
                        &other,
                        "leekscript.runner.values.ClassLeekValue",
                    ));
                }
            },
            Conv::Instance(_, c) => match &v {
                Value::Null => v,
                Value::Instance(i) => {
                    let target = &self.s.classes[*c];
                    if i.class.is_subclass_of(target) {
                        v
                    } else {
                        return Err(fatal_cast(&v, &self.prog.classes[*c].name));
                    }
                }
                other => return Err(fatal_cast(other, &self.prog.classes[*c].name)),
            },
            Conv::Null | Conv::Union(..) => v,
        })
    }

    /// [`Expr::Unbox`]: Java's `((Number) r).longValue()` / `.doubleValue()` /
    /// `((Boolean) r).booleanValue()` on the result of a call through a function value.
    #[cold]
    #[inline(never)]
    fn unbox(&mut self, v: Value, conv: &Conv) -> R<Value> {
        Ok(match (conv, &v) {
            (Conv::Bool(_), Value::Bool(_)) => v,
            (Conv::Bool(_), _) => return Err(fatal_cast(&v, "boolean")),
            (Conv::Int(_), Value::Int(_)) | (Conv::Real(_), Value::Real(_)) => v,
            (Conv::Int(_), Value::Real(r)) => Value::Int(convert::trunc(*r)),
            (Conv::Real(_), Value::Int(i)) => Value::Real(*i as f64),
            (Conv::Int(_) | Conv::Real(_), Value::Big(_)) => self.convert(v, conv)?,
            _ => return Err(fatal_cast(&v, "java.lang.Number")),
        })
    }

    /// A value that is not of the container type `conv` (`null` included unless the type is
    /// nullable) reaching a container conversion: the failure is logged first —
    /// `IMPOSSIBLE_CAST_VALUES(value, type, target)` for `as`,
    /// `WRONG_ARGUMENT_TYPE(site, value, type, target)` elsewhere — then the fatal
    /// `IMPOSSIBLE_CAST` (oracle); v1–3 `Array` conversions go on with an empty array instead.
    #[cold]
    #[inline(never)]
    fn container_cast_failed(&mut self, v: &Value, conv: &Conv, site: i64) -> R<Value> {
        let name = conv_name(conv, &self.prog.classes).unwrap_or_default();
        let legacy = self.s.legacy && matches!(conv, Conv::Array(..));
        // Oracle: a cast exception without message, reported with unknown types.
        let fatal = RuntimeError::host(ErrorCode::ImpossibleCast, vec!["?".into(), "?".into()]);
        let ty = Value::from(v.type_name().as_str());
        let logged = if site == CAST_SITE {
            log_error(
                self,
                ErrorCode::ImpossibleCastValues,
                &[v.clone(), ty, Value::from(name.as_str())],
            )
        } else {
            let target = match conv {
                Conv::Array(..) if legacy => "Array (V1-3)".to_string(),
                Conv::Array(..) => "Array (V4+)".to_string(),
                _ => name,
            };
            log_error(
                self,
                ErrorCode::WrongArgumentType,
                &[
                    Value::from(site.to_string().as_str()),
                    v.clone(),
                    ty,
                    Value::from(target.as_str()),
                ],
            )
        };
        logged?;
        if legacy {
            return legacy::empty(&mut self.s.ctx);
        }
        Err(fatal)
    }

    /// Conversion of an argument to parameter `site` of a direct call: after v1, `null`
    /// passes a container parameter, the call site having checked a value not statically
    /// of the parameter's type ([`Expr::ArgCast`]).
    #[inline]
    fn convert_arg(&mut self, v: Value, conv: &Conv, site: i64) -> R<Value> {
        if v.is_null() && is_container(conv) && !self.s.v1 {
            return Ok(v);
        }
        self.convert_at(v, conv, site)
    }

    /// Conversion of a returned value: `null` passes a container return type, the `return`
    /// having checked a value not statically of that type.
    fn convert_ret(&mut self, v: Value, conv: &Conv) -> R<Value> {
        if v.is_null() && is_container(conv) {
            return Ok(v);
        }
        self.convert(v, conv)
    }

    /// Conversion of a value stored into a field: `null` passes a container field (oracle:
    /// not checked).
    fn convert_field(&mut self, v: Value, conv: &Conv) -> R<Value> {
        if v.is_null() && is_container(conv) {
            return Ok(v);
        }
        self.convert(v, conv)
    }

    /// Conversion of a value stored into a typed container element: v5 also refuses `null`
    /// for a non-nullable element type; before, a container element may be `null` (oracle).
    pub(crate) fn convert_elem(&mut self, v: Value, conv: &Conv) -> R<Value> {
        if v.is_null() {
            if self.s.ctx.v(5)
                && !conv_nullable(conv)
                && let Some(name) = conv_name(conv, &self.prog.classes)
            {
                return Err(leek_cast(&v, &name));
            }
            if matches!(conv, Conv::Array(..) | Conv::Map(..) | Conv::Set(..)) {
                return Ok(v);
            }
        }
        // Oracle (bcc97d9): a `real` element slot converts integers and keeps other values.
        if matches!(conv, Conv::Real(_))
            && !matches!(v, Value::Int(_) | Value::Real(_) | Value::Null)
        {
            return Ok(v);
        }
        self.convert(v, conv)
    }

    /// Cast of an element read from a typed container: numbers are converted between
    /// `integer` and `real`, other kinds must match.
    fn read_cast(&mut self, v: Value, check: &Conv) -> R<Value> {
        match (check, &v) {
            (Conv::Real(_), Value::Int(_)) | (Conv::Int(_), Value::Real(_)) => {
                self.convert(v, check)
            }
            (Conv::Array(..), Value::Array(_) | Value::Null)
            | (Conv::Map(..), Value::Map(_) | Value::Null)
            | (Conv::Set(..), Value::Set(_) | Value::Null) => Ok(v),
            (Conv::Array(..), _) => Err(fatal_cast(&v, "Array")),
            (Conv::Map(..), _) => Err(fatal_cast(&v, "Map")),
            (Conv::Set(..), _) => Err(fatal_cast(&v, "Set")),
            _ => {
                check_kind(&v, check)?;
                Ok(v)
            }
        }
    }

    /// v5 typed content check (operations §3.12): `C(size)` per checked container, each
    /// element must already have the element type.
    fn check_content(&mut self, v: &Value, conv: &Conv) -> R<()> {
        if self.s.skip_content {
            return Ok(());
        }
        match (v, conv) {
            (Value::Array(a), Conv::Array(_, e)) if !e.is_none() => {
                // Element by element, without a copy of the array: checking elements only
                // charges, nothing changes the array meanwhile.
                let n = a.len();
                self.s.ctx.charge(n as i64)?;
                for i in 0..n {
                    let x = a.get(i).unwrap_or_default();
                    self.check_element(&x, e)?;
                }
            }
            (Value::Set(st), Conv::Set(_, e)) if !e.is_none() => {
                let items = st.values();
                self.s.ctx.charge(items.len() as i64)?;
                for x in &items {
                    self.check_element(x, e)?;
                }
            }
            (Value::Map(m), Conv::Map(_, k, e)) if !e.is_none() || !k.is_none() => {
                let entries = m.entries();
                self.s.ctx.charge(entries.len() as i64)?;
                for (kx, x) in &entries {
                    self.check_element(kx, k)?;
                    self.check_element(x, e)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn check_element(&mut self, x: &Value, conv: &Conv) -> R<()> {
        let ok = match (conv, x) {
            (Conv::None, _) => true,
            (c, Value::Null) => conv_nullable(c),
            (Conv::Int(_), Value::Int(_))
            | (Conv::Real(_), Value::Real(_) | Value::Int(_))
            | (Conv::Bool(_), Value::Bool(_))
            | (Conv::Big(_), Value::Big(_))
            | (Conv::Str(_), Value::Str(_))
            | (Conv::Interval(_), Value::Interval(_))
            | (Conv::Object(_), Value::Object(_) | Value::Instance(_))
            | (Conv::Function(_), Value::Function(_) | Value::Class(_))
            | (Conv::ClassValue(_), Value::Class(_)) => true,
            (Conv::Array(..), Value::Array(_))
            | (Conv::Map(..), Value::Map(_))
            | (Conv::Set(..), Value::Set(_)) => {
                self.check_content(x, conv)?;
                true
            }
            (Conv::Instance(_, c), Value::Instance(i)) => {
                i.class.is_subclass_of(&self.s.classes[*c])
            }
            (Conv::Union(_, ms), _) => ms.iter().any(|m| self.check_element(x, m).is_ok()),
            _ => false,
        };
        if ok {
            Ok(())
        } else {
            let name = conv_name(conv, &self.prog.classes).unwrap_or_default();
            Err(leek_cast(x, &name))
        }
    }

    // -----------------------------------------------------------------------------------------
    // Function values

    fn new_function(
        &mut self,
        name: FunctionName,
        receiver: Option<Value>,
        payload: FnPayload,
    ) -> Value {
        self.s.next_fn_id += 1;
        let payload = Rc::new(payload);
        if let FnPayload::Closure { env, this, .. } = &*payload
            && (!env.is_empty() || !this.borrow().is_null())
        {
            self.s.track_closure(&payload);
        }
        Value::Function(Rc::new(Function {
            id: self.s.next_fn_id,
            name,
            receiver,
            payload: Some(payload),
        }))
    }

    pub(crate) fn named_value(&mut self, f: FuncIdx) -> Value {
        if let Some(v) = &self.s.named[f] {
            return v.clone();
        }
        let name = FunctionName::Named(Rc::from(self.prog.funcs[f].name.as_str()));
        let v = self.new_function(
            name,
            None,
            FnPayload::Closure {
                func: f,
                env: self.s.no_env.clone(),
                this: RefCell::new(Value::Null),
                class: None,
            },
        );
        self.s.named[f] = Some(v.clone());
        v
    }

    /// The value of a host function (identity kept per id).
    fn host_value(&mut self, h: &Rc<HostFn>) -> Value {
        if let Some(v) = self.s.host_values.get(&h.id) {
            return v.clone();
        }
        let name = FunctionName::Named(Rc::from(h.name.as_str()));
        let v = self.new_function(name, None, FnPayload::Host(h.clone()));
        self.s.host_values.insert(h.id, v.clone());
        v
    }

    /// Calls a host function by id through the host (its fixed cost was charged by the
    /// caller).
    fn call_host(&mut self, id: FnId, args: &[Value]) -> R<Value> {
        let Some(host) = self.host.take() else {
            // Only reachable when a program compiled against a manifest runs without a host.
            return Err(RuntimeError::with_params(
                ErrorCode::UnknownError,
                vec![format!("host function {id} called without a host")],
            ));
        };
        let r = host.call(id, args, self);
        self.host = Some(host);
        self.s.ret_cell = false;
        r
    }

    fn method_value(
        &mut self,
        class: ClassIdx,
        name: &str,
        receiver: Option<Value>,
        kind: u8,
        checked: Checked,
    ) -> Value {
        let fname = FunctionName::Method {
            class: Rc::from(self.prog.classes[class].name.as_str()),
            method: Rc::from(name),
        };
        let payload = match kind {
            0 => FnPayload::Bound {
                class,
                name: name.to_string(),
                checked,
            },
            1 => FnPayload::Unbound {
                class,
                name: name.to_string(),
                checked,
            },
            _ => FnPayload::Static {
                class,
                name: name.to_string(),
                checked,
            },
        };
        if kind == 0 {
            return self.new_function(fname, receiver, payload);
        }
        let key = (class, name.to_string(), kind, checked);
        if let Some(v) = self.s.method_values.get(&key) {
            return v.clone();
        }
        let v = self.new_function(fname, receiver, payload);
        self.s.method_values.insert(key, v.clone());
        v
    }

    // -----------------------------------------------------------------------------------------
    // Running

    /// Runs the main block; returns its result.
    pub fn run_main(&mut self) -> R<Value> {
        let main = &self.prog.funcs[0];
        let mut frame = Frame::new(main.slots, self.s.no_env.clone(), Value::Null, None);
        self.s.lines.push((0, 0));
        if self.s.prof.is_some() {
            self.prof_enter(0);
        }
        let (r, kept) = self.run_any(0, &mut frame);
        self.leave_frame(r.is_err());
        if let Some((temps, iters, keep)) = kept {
            self.give_temps(temps, iters, keep);
        }
        match r? {
            Flow::Return(v) => Ok(v),
            _ => Ok(Value::Null),
        }
    }

    /// Interprets the body of function `fi` in `frame`.
    fn run_body(&mut self, fi: FuncIdx, frame: &mut Frame) -> R<Flow> {
        let prog = self.prog;
        self.exec_block(&prog.funcs[fi].body, frame)
    }

    /// Runs the body of function `fi` in `frame`, its parameters bound in the frame: through
    /// the backend when it compiled it (then with its buffers, the locals it kept still in
    /// them, and how many), else by interpretation.
    #[allow(clippy::type_complexity)]
    fn run_any(
        &mut self,
        fi: FuncIdx,
        frame: &mut Frame,
    ) -> (R<Flow>, Option<(Vec<Value>, Vec<(ForIter, Value)>, u32)>) {
        let Some((b, lay)) = self.backend.and_then(|b| Some((b, b.layout(fi)?))) else {
            return (self.run_body(fi, frame), None);
        };
        let (mut temps, mut iters) = self.take_temps(lay);
        let prog = self.prog;
        for (p, &t) in prog.funcs[fi].params.iter().zip(&lay.param_temps) {
            if t != backend::NO_TEMP {
                temps[t as usize] =
                    match std::mem::replace(&mut frame.slots[p.slot], Slot::Val(Value::Null)) {
                        Slot::Val(v) => v,
                        other => other.get(),
                    };
            }
        }
        let r = self.run_compiled(fi, b, lay, frame, &mut temps, &mut iters);
        (r, Some((temps, iters, lay.keep)))
    }

    /// Buffers for a compiled body of layout `lay` (from the pools), its temporaries null.
    #[inline(always)]
    fn take_temps(&mut self, lay: &backend::BodyLayout) -> (Vec<Value>, Vec<(ForIter, Value)>) {
        let mut temps = self.s.temp_pool.pop().unwrap_or_default();
        let n = lay.temps() as usize;
        if temps.len() < n {
            temps.resize(n, Value::Null);
        }
        let k = lay.iters() as usize;
        let iters = if k == 0 {
            Vec::new()
        } else {
            let mut iters = self.s.iter_pool.pop().unwrap_or_default();
            if iters.len() < k {
                iters.resize_with(k, || (ForIter::Done, Value::Null));
            }
            iters
        };
        (temps, iters)
    }

    /// Drops the first `keep` temporaries of a finished compiled body (its locals, dropped
    /// with its frame) and keeps the buffers for the next calls.
    #[inline(always)]
    fn give_temps(&mut self, mut temps: Vec<Value>, iters: Vec<(ForIter, Value)>, keep: u32) {
        for t in temps.iter_mut().take(keep as usize) {
            if !t.is_null() {
                discard(std::mem::take(t));
            }
        }
        if self.s.temp_pool.len() < POOL_MAX {
            self.s.temp_pool.push(temps);
        }
        if iters.capacity() == 0 {
            // Nothing allocated: nothing to free.
            std::mem::forget(iters);
        } else if self.s.iter_pool.len() < POOL_MAX {
            self.s.iter_pool.push(iters);
        }
    }

    /// Runs the compiled body of `fi` (layout `lay`, parameters bound) in `frame` with the
    /// buffers `temps` and `iters`; the locals it kept in its first temporaries are still
    /// there.
    #[inline(always)]
    fn run_compiled(
        &mut self,
        fi: FuncIdx,
        b: &dyn backend::Backend,
        lay: &backend::BodyLayout,
        frame: &mut Frame,
        temps: &mut Vec<Value>,
        iters: &mut Vec<(ForIter, Value)>,
    ) -> R<Flow> {
        let mut body = backend::Body::with(self, frame, temps, iters, lay.temps() as usize);
        let r = b.run(fi, &mut body);
        // Values the body kept itself in other temporaries go back to the frame, to be
        // dropped with it.
        for &(slot, t) in &lay.restore {
            body.restore_slot(slot, t);
        }
        let ret = body.finish(lay.keep as usize);
        match r {
            Ok(backend::Exit::End) => Ok(Flow::Normal),
            Ok(backend::Exit::Return) => Ok(Flow::Return(ret)),
            Err(e) => Err(e),
        }
    }

    fn exec_block(&mut self, stmts: &[Stmt], f: &mut Frame) -> R<Flow> {
        for s in stmts {
            match self.exec(s, f)? {
                Flow::Normal => {}
                other => return Ok(other),
            }
        }
        Ok(Flow::Normal)
    }

    fn charge(&mut self, n: i64) -> R<()> {
        self.s.ctx.charge(n)
    }

    /// Pops the current frame's position; on an error, records the trace first (innermost
    /// frame first) unless an inner frame already did.
    fn leave_frame(&mut self, error: bool) {
        if error && self.s.error_trace.is_none() {
            self.s.error_trace = Some(self.trace_text());
        }
        self.s.lines.pop();
        if self.s.prof.is_some() {
            self.prof_leave();
        }
    }

    /// Profiling: function `fi` starts.
    #[cold]
    #[inline(never)]
    fn prof_enter(&mut self, fi: FuncIdx) {
        let now = self.s.ctx.ops.operations();
        if let Some(p) = self.s.prof.as_deref_mut() {
            p.enter(fi, now);
        }
    }

    /// Profiling: the running function returns.
    #[cold]
    #[inline(never)]
    fn prof_leave(&mut self) {
        let now = self.s.ctx.ops.operations();
        if let Some(p) = self.s.prof.as_deref_mut() {
            p.leave(now);
        }
    }

    /// Profiling: a statement on `line` of `file` starts.
    #[cold]
    #[inline(never)]
    fn prof_line(&mut self, file: u32, line: u32) {
        let now = self.s.ctx.ops.operations();
        if let Some(p) = self.s.prof.as_deref_mut() {
            p.line(file, line, now);
        }
    }

    /// Profiling: lambda `fi` is created at the current position.
    #[cold]
    #[inline(never)]
    fn prof_created(&mut self, fi: FuncIdx) {
        let (file, line) = self.s.lines.last().copied().unwrap_or((0, 0));
        if let Some(p) = self.s.prof.as_deref_mut() {
            p.created(fi, file, line);
        }
    }

    /// `\t▶ AI <file>, line <n>\n` per frame with a known position, innermost first.
    fn trace_text(&self) -> String {
        let mut out = String::new();
        for &(file, line) in self.s.lines.iter().rev() {
            if line == 0 {
                continue;
            }
            let name = self
                .prog
                .files
                .get(file as usize)
                .map_or("", String::as_str);
            out.push_str(&format!("\t\u{25b6} AI {name}, line {line}\n"));
        }
        out
    }

    fn exec(&mut self, s: &Stmt, f: &mut Frame) -> R<Flow> {
        match s {
            Stmt::Line(file, line) => {
                if let Some(top) = self.s.lines.last_mut() {
                    *top = (*file, *line);
                }
                if self.s.prof.is_some() {
                    self.prof_line(*file, *line);
                }
                Ok(Flow::Normal)
            }
            Stmt::Expr(e, cost) => {
                self.eval(e, f)?;
                if *cost > 0 {
                    self.charge(*cost)?;
                }
                Ok(Flow::Normal)
            }
            Stmt::Result(e, cost) => {
                let v = self.eval(e, f)?;
                if *cost > 0 {
                    self.charge(*cost)?;
                }
                Ok(Flow::Return(v))
            }
            Stmt::Decl {
                slot,
                boxed,
                init,
                conv,
                default: _,
                cost,
                box_charge,
            } => {
                if *boxed {
                    let cell: Cell = Rc::new(RefCell::new(Value::Null));
                    f.slots[*slot] = Slot::Cell(cell.clone());
                    let v = match init {
                        Some(e) => {
                            let v = self.eval(e, f)?;
                            self.convert(v, conv)?
                        }
                        None => self.type_default(conv, true)?,
                    };
                    *cell.borrow_mut() = v;
                    if *box_charge {
                        self.charge(1)?;
                    }
                    if *cost > 0 {
                        self.charge(*cost)?;
                    }
                } else {
                    let v = match init {
                        Some(e) => {
                            let v = self.eval(e, f)?;
                            self.convert(v, conv)?
                        }
                        None => self.type_default(conv, true)?,
                    };
                    set_slot(&mut f.slots[*slot], Slot::Val(v));
                    self.charge(*cost)?;
                }
                Ok(Flow::Normal)
            }
            Stmt::Global {
                index,
                init,
                conv,
                cost,
            } => {
                if !self.s.globals_init[*index] {
                    self.s.globals_init[*index] = true;
                    let v = match init {
                        Some(e) => {
                            let v = self.eval(e, f)?;
                            self.convert(v, conv)?
                        }
                        None => self.type_default(conv, true)?,
                    };
                    self.s.globals[*index] = v;
                    if *cost > 0 {
                        self.charge(*cost)?;
                    }
                    self.charge(1)?;
                }
                Ok(Flow::Normal)
            }
            Stmt::Return(e, cost) => {
                if *cost > 0 {
                    self.charge(*cost)?;
                }
                let v = match e {
                    Some(e) => self.eval(e, f)?,
                    None => Value::Null,
                };
                Ok(Flow::Return(v))
            }
            Stmt::ReturnOpt(e, cost) => {
                if *cost > 0 {
                    self.charge(*cost)?;
                }
                let v = match e {
                    Some(e) => self.eval(e, f)?,
                    None => return Ok(Flow::Return(Value::Null)),
                };
                if truthy(&v) {
                    Ok(Flow::Return(v))
                } else {
                    Ok(Flow::Normal)
                }
            }
            Stmt::If(c, a, b) => {
                let cv = self.eval(c, f)?;
                if truthy(&cv) {
                    self.exec_block(a, f)
                } else {
                    self.exec_block(b, f)
                }
            }
            Stmt::While(c, body) => {
                loop {
                    let cv = self.eval(c, f)?;
                    if !truthy(&cv) {
                        break;
                    }
                    self.charge(1)?;
                    match self.exec_block(body, f)? {
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        _ => {}
                    }
                }
                Ok(Flow::Normal)
            }
            Stmt::DoWhile(body, c) => {
                loop {
                    self.charge(1)?;
                    match self.exec_block(body, f)? {
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        _ => {}
                    }
                    let cv = self.eval(c, f)?;
                    if !truthy(&cv) {
                        break;
                    }
                }
                Ok(Flow::Normal)
            }
            Stmt::For {
                init,
                cond,
                incr,
                body,
            } => {
                if let Flow::Return(v) = self.exec_block(init, f)? {
                    return Ok(Flow::Return(v));
                }
                loop {
                    let cv = self.eval(cond, f)?;
                    if !truthy(&cv) {
                        break;
                    }
                    self.charge(1)?;
                    match self.exec_block(body, f)? {
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        _ => {}
                    }
                    self.eval(incr, f)?;
                }
                Ok(Flow::Normal)
            }
            Stmt::ForIn {
                key,
                value,
                iterable,
                decl_cost,
                fresh_boxes,
                elem_cost,
                body,
            } => self.foreach(
                key.as_ref(),
                value,
                iterable,
                (*decl_cost, *elem_cost),
                fresh_boxes,
                body,
                f,
            ),
            Stmt::Switch {
                subject,
                subject_cost,
                clauses,
                shape,
            } => self.switch(subject, *subject_cost, clauses, shape, f),
            Stmt::Break => {
                self.charge(1)?;
                Ok(Flow::Break)
            }
            Stmt::Continue => {
                self.charge(1)?;
                Ok(Flow::Continue)
            }
            Stmt::Block(b) => self.exec_block(b, f),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn foreach(
        &mut self,
        key: Option<&Place>,
        value: &Place,
        iterable: &Expr,
        (decl_cost, elem_cost): (i64, i64),
        fresh: &[usize],
        body: &[Stmt],
        f: &mut Frame,
    ) -> R<Flow> {
        let c = self.eval(iterable, f)?;
        let iterable_ok = matches!(
            c,
            Value::Array(_) | Value::Map(_) | Value::Set(_) | Value::Interval(_) | Value::Legacy(_)
        );
        // Legacy spec §3.7: v1 silently skips a non-iterable value.
        if !iterable_ok && self.s.v1 {
            return Ok(Flow::Normal);
        }
        if !iterable_ok {
            log_error(self, ErrorCode::NotIterable, std::slice::from_ref(&c))?;
            return Ok(Flow::Normal);
        }
        for &slot in fresh {
            f.slots[slot] = Slot::Cell(Rc::new(RefCell::new(Value::Null)));
        }
        self.charge(decl_cost)?;
        foreach_steps(self, key, value, c, body, elem_cost, f)
    }

    fn switch(
        &mut self,
        subject: &Expr,
        subject_cost: i64,
        clauses: &[SwitchClause],
        shape: &SwitchShape,
        f: &mut Frame,
    ) -> R<Flow> {
        let s = self.eval(subject, f)?;
        if subject_cost > 0 {
            self.charge(subject_cost)?;
        }
        let default = clauses.iter().position(|c| c.is_default);
        let mut selected: Option<Option<usize>> = None;
        match shape {
            SwitchShape::Int { table, guarded } => {
                let matches_kind = matches!(s, Value::Int(_));
                if matches_kind || !guarded {
                    self.charge(1)?;
                    let i = match s {
                        Value::Int(i) => Some(i),
                        _ => None,
                    };
                    selected = Some(
                        table
                            .iter()
                            .find(|(v, _)| Some(*v) == i)
                            .map(|x| x.1)
                            .or(default),
                    );
                }
            }
            SwitchShape::Str { table, guarded } => {
                let matches_kind = matches!(s, Value::Str(_));
                if matches_kind || !guarded {
                    self.charge(1)?;
                    let st = match &s {
                        Value::Str(x) => Some(x.to_string_lossy()),
                        _ => None,
                    };
                    selected = Some(
                        table
                            .iter()
                            .find(|(v, _)| Some(v) == st.as_ref())
                            .map(|x| x.1)
                            .or(default),
                    );
                }
            }
            SwitchShape::Chain => {}
        }
        let start = match selected {
            Some(x) => x,
            None => {
                let mut found = None;
                for (ci, c) in clauses.iter().enumerate() {
                    // A clause holding `default` is only reached as the default.
                    if c.labels.is_empty() || c.is_default {
                        continue;
                    }
                    let mut m = false;
                    for l in &c.labels {
                        let lv = self.eval(l, f)?;
                        if operators::loose_eq(&mut self.s.ctx, &s, &lv)? {
                            m = true;
                            break;
                        }
                    }
                    self.charge(c.test_cost)?;
                    if m {
                        found = Some(ci);
                        break;
                    }
                }
                found.or(default)
            }
        };
        let Some(start) = start else {
            return Ok(Flow::Normal);
        };
        for c in &clauses[start..] {
            self.charge(1)?;
            match self.exec_block(&c.body, f)? {
                Flow::Normal => {}
                Flow::Break => return Ok(Flow::Normal),
                other => return Ok(other),
            }
        }
        Ok(Flow::Normal)
    }

    // -----------------------------------------------------------------------------------------
    // Places

    fn read_place(&mut self, p: &Place, f: &mut Frame, obj: Option<(&Value, &Value)>) -> R<Value> {
        match p {
            Place::Local(s, _) | Place::Boxed(s, _) => Ok(f.slots[*s].get()),
            Place::Capture(i, _) => Ok(f
                .env
                .get(*i)
                .map(|c| c.borrow().clone())
                .unwrap_or_default()),
            Place::Global(g, _) => Ok(self.s.globals[*g].clone()),
            Place::ThisField(n) => {
                let this = f.this.clone();
                self.get_field_direct(&this, n)
            }
            Place::Static(c, n) => self.get_static(*c, n, f.class),
            Place::Index(..) | Place::Member(..) => {
                let (o, k) = obj.expect("evaluated receiver");
                match p {
                    Place::Index(..) => self.index_get(o, k, f.class),
                    _ => {
                        let name = member_name(p, k);
                        self.get_member(o, &name, f.class)
                    }
                }
            }
            Place::Invalid => Ok(Value::Null),
        }
    }

    fn write_simple(&mut self, p: &Place, f: &mut Frame, v: Value) -> R<Value> {
        match p {
            Place::Local(s, conv) => {
                let v = self.convert(v, conv)?;
                match &f.slots[*s] {
                    Slot::Cell(c) => *c.borrow_mut() = v.clone(),
                    Slot::Val(_) => set_slot(&mut f.slots[*s], Slot::Val(v.clone())),
                    Slot::Elem(e) => {
                        e.0.put(e.1.clone(), v.clone())?;
                    }
                }
                Ok(v)
            }
            Place::Boxed(s, conv) => {
                let v = self.convert(v, conv)?;
                match &f.slots[*s] {
                    Slot::Cell(c) => *c.borrow_mut() = v.clone(),
                    Slot::Val(_) => f.slots[*s] = Slot::Cell(Rc::new(RefCell::new(v.clone()))),
                    Slot::Elem(e) => {
                        e.0.put(e.1.clone(), v.clone())?;
                    }
                }
                Ok(v)
            }
            Place::Capture(i, conv) => {
                let v = self.convert(v, conv)?;
                if let Some(c) = f.env.get(*i) {
                    *c.borrow_mut() = v.clone();
                }
                Ok(v)
            }
            Place::Global(g, conv) => {
                let v = self.convert(v, conv)?;
                self.s.globals[*g] = v.clone();
                Ok(v)
            }
            Place::ThisField(n) => {
                let this = f.this.clone();
                self.set_field_direct(&this, n, v)
            }
            Place::Static(c, n) => self.set_static(*c, n, v),
            _ => Ok(Value::Null),
        }
    }

    fn write_obj(
        &mut self,
        p: &Place,
        o: &Value,
        k: &Value,
        v: Value,
        class: Option<ClassIdx>,
    ) -> R<Value> {
        match p {
            Place::Index(_, _, kc, vc) => {
                let k = self.convert_elem(k.clone(), kc)?;
                let v = self.convert_elem(v, vc)?;
                self.index_set(o, &k, v, class)
            }
            _ => {
                let name = member_name(p, k);
                self.set_member(o, &name, v, class)
            }
        }
    }

    /// Evaluates the receiver and key of an element/member place.
    fn place_parts(&mut self, p: &Place, f: &mut Frame) -> R<Option<(Value, Value)>> {
        match p {
            Place::Index(o, k, ..) => {
                let o = self.eval(o, f)?;
                let k = self.eval(k, f)?;
                Ok(Some((o, k)))
            }
            // The name is read from the place itself ([`member_name`]).
            Place::Member(o, _) => {
                let o = self.eval(o, f)?;
                Ok(Some((o, Value::Null)))
            }
            _ => Ok(None),
        }
    }

    fn assign(&mut self, p: &Place, value: &Expr, f: &mut Frame) -> R<Value> {
        match self.place_parts(p, f)? {
            Some((o, k)) => {
                let v = self.eval(value, f)?;
                self.write_obj(p, &o, &k, v, f.class)
            }
            None => {
                let v = self.eval(value, f)?;
                self.write_simple(p, f, v)
            }
        }
    }

    fn compute(&mut self, op: AssignOp, a: &Value, b: &Value, in_place: bool) -> R<Value> {
        let ctx = &mut self.s.ctx;
        Ok(match op {
            AssignOp::Add => {
                if in_place {
                    operators::add_assign(self, a, b)?
                } else {
                    operators::add(self, a, b)?
                }
            }
            AssignOp::Sub => operators::sub(ctx, a, b)?,
            AssignOp::Mul => operators::mul(ctx, a, b)?,
            AssignOp::Div => operators::div(ctx, a, b)?,
            AssignOp::IntDiv => operators::intdiv(ctx, a, b)?,
            AssignOp::Mod => operators::rem(ctx, a, b)?,
            AssignOp::Pow => operators::pow(ctx, a, b)?,
            AssignOp::Shl => operators::bit_op(ctx, BitOp::Shl, a, b)?,
            AssignOp::Shr => operators::bit_op(ctx, BitOp::Shr, a, b)?,
            AssignOp::UShr => operators::bit_op(ctx, BitOp::UShr, a, b)?,
            AssignOp::BitAnd => operators::bit_op(ctx, BitOp::And, a, b)?,
            AssignOp::BitOr => operators::bit_op(ctx, BitOp::Or, a, b)?,
            AssignOp::BitXor => operators::bit_op(ctx, BitOp::Xor, a, b)?,
            AssignOp::DivV1 => operators::div_v1(self, a, b)?,
            AssignOp::ModV1 => operators::rem_v1(self, a, b)?,
        })
    }

    fn compound(&mut self, op: AssignOp, p: &Place, value: &Expr, f: &mut Frame) -> R<Value> {
        match p {
            Place::Index(..) | Place::Member(..) => {
                let (o, k) = self.place_parts(p, f)?.unwrap_or_default();
                let v = self.eval(value, f)?;
                self.compound_obj(op, p, o, k, v, f)
            }
            _ => {
                let old = self.compound_old(op, p, f)?;
                let v = self.eval(value, f)?;
                self.compound_finish(op, p, old, v, f)
            }
        }
    }

    /// `o[k] op= v` / `o.name op= v` once the object, the key (the name for a member) and the
    /// value are evaluated.
    fn compound_obj(
        &mut self,
        op: AssignOp,
        p: &Place,
        o: Value,
        k: Value,
        v: Value,
        f: &mut Frame,
    ) -> R<Value> {
        let v5 = self.s.ctx.v(5);
        match p {
            Place::Index(_, _, _, vc) => {
                let bit = matches!(
                    op,
                    AssignOp::Shl
                        | AssignOp::Shr
                        | AssignOp::UShr
                        | AssignOp::BitAnd
                        | AssignOp::BitOr
                        | AssignOp::BitXor
                );
                match &o {
                    // Legacy spec §3.1.6: the element is got or created (null), then updated.
                    Value::Legacy(a) => {
                        let key = self.legacy_slot(a, &k)?;
                        let old = a.get(&key).unwrap_or_default();
                        let r = self.compute(op, &old, &v, false)?;
                        a.set_existing(&key, r.clone());
                        Ok(r)
                    }
                    Value::Array(a) => {
                        let Some(i) = access::array_write_index(self, a, &k)? else {
                            return Ok(if bit { Value::Int(0) } else { Value::Null });
                        };
                        let old = a.get(i).unwrap_or_default();
                        let r = self.compute(op, &old, &v, v5)?;
                        let stored = self.convert_elem(r.clone(), vc)?;
                        a.set(i, stored.clone());
                        // Oracle: bitwise operators on boolean elements yield the stored
                        // boolean (`a[0] |= true`).
                        Ok(if bit && matches!(vc, Conv::Bool(_)) {
                            stored
                        } else {
                            r
                        })
                    }
                    Value::Map(m) => {
                        // Oracle: read `U(2)` then write `U(3)`.
                        self.s.ctx.charge_unchecked(5);
                        if v5 && self.s.ctx.strict && !m.contains_key(&k) {
                            return Err(RuntimeError::new(ErrorCode::MapKeyNotFound));
                        }
                        let old = m.get(&k).unwrap_or_default();
                        let r = self.compute(op, &old, &v, v5)?;
                        let stored = self.convert_elem(r.clone(), vc)?;
                        m.insert(k, stored)?;
                        Ok(r)
                    }
                    Value::Object(_) | Value::Instance(_) | Value::Class(_) => {
                        let name = render::to_lstr(self, &k)?.to_string_lossy();
                        self.compound_member(op, &o, &name, v, f.class)
                    }
                    // Oracle: v1–2 ignore an update of a non-container element; v3 logs
                    // `VALUE_IS_NOT_AN_ARRAY` once.
                    _ if self.s.legacy => {
                        if self.s.ctx.v(3) {
                            log_error(
                                self,
                                ErrorCode::ValueIsNotAnArray,
                                std::slice::from_ref(&o),
                            )?;
                        }
                        Ok(Value::Null)
                    }
                    _ => {
                        let old = self.index_get(&o, &k, f.class)?;
                        let r = self.compute(op, &old, &v, v5)?;
                        self.index_set(&o, &k, r, f.class)
                    }
                }
            }
            _ => {
                let name = member_name(p, &k);
                self.compound_member(op, &o, &name, v, f.class)
            }
        }
    }

    /// The current value of the target of a compound assignment on a variable, global,
    /// `this` field or static field (read before the right operand is evaluated).
    fn compound_old(&mut self, op: AssignOp, p: &Place, f: &mut Frame) -> R<Value> {
        if let Place::Static(c, n) = p {
            return self.get_static(*c, n, f.class);
        }
        let mut old = self.read_place(p, f, None)?;
        // A null in a `big_integer?` slot is converted first for the operators that
        // follow the static type (`\ & | ^ << >> >>>`, semantics §2.4.2).
        let static_big_op = matches!(
            op,
            AssignOp::IntDiv
                | AssignOp::BitAnd
                | AssignOp::BitOr
                | AssignOp::BitXor
                | AssignOp::Shl
                | AssignOp::Shr
                | AssignOp::UShr
        );
        // Oracle: only for plain locals, globals and implicit `this` fields (a captured
        // variable lives in an untyped wrapper; statics and `this.f` are dynamic).
        let big_slot = match p {
            Place::Local(_, Conv::Big(_)) | Place::Global(_, Conv::Big(_)) => true,
            Place::ThisField(n) => match &f.this {
                Value::Instance(i) => matches!(self.field_conv(i, n), Conv::Big(_)),
                _ => false,
            },
            _ => false,
        };
        if static_big_op && old.is_null() && big_slot {
            let b = to_big(&mut self.s.ctx, &old)?;
            let ram = self.s.ctx.ram.clone();
            old = Value::big(&ram, b)?;
        }
        Ok(old)
    }

    /// Completes a compound assignment begun by [`Vm::compound_old`] with the evaluated right
    /// operand.
    fn compound_finish(
        &mut self,
        op: AssignOp,
        p: &Place,
        old: Value,
        v: Value,
        f: &mut Frame,
    ) -> R<Value> {
        let v5 = self.s.ctx.v(5);
        if let Place::Static(c, n) = p {
            let r = self.compute(op, &old, &v, v5)?;
            return self.set_static(*c, n, r);
        }
        self.compound_simple(op, p, old, v, f)
    }

    /// `o.name op= v` (also `o[name] op= v` on objects, instances and class values).
    fn compound_member(
        &mut self,
        op: AssignOp,
        o: &Value,
        name: &str,
        v: Value,
        from: Option<ClassIdx>,
    ) -> R<Value> {
        let v5 = self.s.ctx.v(5);
        {
            {
                if let Value::Object(obj) = o {
                    let lname = LStr::from(name);
                    match obj.field(&lname) {
                        None => return Err(RuntimeError::new(ErrorCode::UnknownField)),
                        Some(fl) if fl.is_final => {
                            log_error(
                                self,
                                ErrorCode::CannotAssignFinalField,
                                &[Value::from("Object"), Value::from(name)],
                            )?;
                            return Ok(Value::Null);
                        }
                        Some(fl) => {
                            let r = self.compute(op, &fl.value, &v, v5)?;
                            obj.set(lname, r.clone())?;
                            return Ok(r);
                        }
                    }
                }
                if let Value::Class(c) = o
                    && let Some(ci) = Self::class_idx(c)
                {
                    let Some((dc, j)) = self.static_field(ci, name) else {
                        return Err(RuntimeError::new(ErrorCode::UnknownField));
                    };
                    // Oracle: one visibility check (v5) for the whole operation.
                    if !self.static_writable(dc, j, name, from)? {
                        return Ok(Value::Null);
                    }
                    if self.prog.classes[dc].static_fields[j].is_final {
                        return Err(RuntimeError::new(ErrorCode::CannotAssignFinalField));
                    }
                    let old = self.s.classes[dc].statics.borrow()[j].clone();
                    let r = self.compute(op, &old, &v, v5)?;
                    return self.set_static(ci, name, r);
                }
                if self.field_denied(o, name, from)? {
                    return Ok(Value::Null);
                }
                let old = self.get_member(o, name, from)?;
                let r = self.compute(op, &old, &v, v5)?;
                self.set_member(o, name, r, from)
            }
        }
    }

    /// Compound assignment on a variable, global or `this` field, the target's value and the
    /// right operand evaluated.
    fn compound_simple(
        &mut self,
        op: AssignOp,
        p: &Place,
        old: Value,
        mut v: Value,
        f: &mut Frame,
    ) -> R<Value> {
        let v5 = self.s.ctx.v(5);
        {
            {
                // v5: adding an element to a typed field checks the element.
                if v5
                    && op == AssignOp::Add
                    && let Place::ThisField(n) = p
                    && let Value::Instance(i) = &f.this
                {
                    match (self.field_content_conv(i, n), &v) {
                        (Conv::Array(_, e), x) | (Conv::Set(_, e), x)
                            if !matches!(x, Value::Array(_) | Value::Set(_)) =>
                        {
                            v = self.convert_elem(v, &e)?;
                        }
                        _ => {}
                    }
                }
                // v5: adding an element to a typed container checks the element.
                if v5
                    && op == AssignOp::Add
                    && let Place::Local(_, conv)
                    | Place::Boxed(_, conv)
                    | Place::Capture(_, conv)
                    | Place::Global(_, conv) = p
                {
                    match (conv, &v) {
                        (Conv::Array(_, e), x) if !matches!(x, Value::Array(_)) => {
                            v = self.convert_elem(v, e)?;
                        }
                        (Conv::Set(_, e), x) if !matches!(x, Value::Set(_)) => {
                            v = self.convert_elem(v, e)?;
                        }
                        _ => {}
                    }
                }
                // Legacy spec §6: v1 only extends legacy arrays in place.
                // Oracle: v1 extends a legacy array in place whatever the target, and
                // nothing else (sets use `+`).
                let in_place = if self.s.v1 {
                    matches!(old, Value::Legacy(_))
                } else {
                    v5 || matches!(p, Place::Local(..))
                };
                let r = self.compute(op, &old, &v, in_place)?;
                let r = if op == AssignOp::Div {
                    match r {
                        Value::Int(i) => Value::Real(i as f64),
                        r => r,
                    }
                } else {
                    r
                };
                // The result of an operation on a typed slot needs no content check.
                self.s.skip_content = true;
                let stored = self.write_simple(p, f, r.clone());
                self.s.skip_content = false;
                let stored = stored?;
                // Plain locals and globals yield the stored value; cells and fields the
                // computed one (before the slot conversion).
                if matches!(p, Place::Local(..) | Place::Global(..)) {
                    Ok(stored)
                } else {
                    Ok(r)
                }
            }
        }
    }

    /// Gets or creates the element of a legacy array for an in-place update (lookup `U(2)`,
    /// creation of a null element when the key is new); returns the normalised key.
    fn legacy_slot(&mut self, a: &LegacyArray, k: &Value) -> R<Value> {
        let key = legacy::key(&mut self.s.ctx, k)?;
        legacy::lookup_charge(&mut self.s.ctx, a, &key);
        if a.put_if_absent(key.clone())? {
            legacy::create_charge(&mut self.s.ctx, a.len())?;
        }
        Ok(key)
    }

    fn coalesce_assign(&mut self, p: &Place, value: &Expr, f: &mut Frame) -> R<Value> {
        let parts = self.place_parts(p, f)?;
        // Oracle: `a[k] ??= v` on a legacy array is one get-or-create.
        if let (Place::Index(..), Some((Value::Legacy(a), k))) = (p, &parts) {
            let key = self.legacy_slot(a, k)?;
            let cur = a.get(&key).unwrap_or_default();
            if !cur.is_null() {
                return Ok(cur);
            }
            let v = self.eval(value, f)?;
            a.set_existing(&key, v.clone());
            return Ok(v);
        }
        // Oracle: `a[i] ??= v` on an array is one element access (`U(2)`).
        if let (Place::Index(_, _, _, vc), Some((Value::Array(a), k))) = (p, &parts) {
            let Some(i) = access::array_write_index(self, a, k)? else {
                return Ok(Value::Null);
            };
            let cur = a.get(i).unwrap_or_default();
            if !cur.is_null() {
                return Ok(cur);
            }
            // Oracle: `??=` stores the value without the element conversion
            // (`m[1] ??= null` keeps null in a `Map<integer, integer>`).
            let _ = vc;
            let v = self.eval(value, f)?;
            a.set(i, v.clone());
            return Ok(v);
        }
        let cur = match &parts {
            Some((o, k)) => self.read_place(p, f, Some((o, k)))?,
            None => self.read_place(p, f, None)?,
        };
        if !cur.is_null() {
            return Ok(cur);
        }
        let v = self.eval(value, f)?;
        match parts {
            Some((o, k)) if matches!(p, Place::Index(..)) => self.index_set(&o, &k, v, f.class),
            Some((o, k)) => self.write_obj(p, &o, &k, v, f.class),
            None => self.write_simple(p, f, v),
        }
    }

    fn box_step(&mut self, v: &Value, inc: bool, prefix: bool) -> R<(Option<Value>, Value)> {
        // Box rules (semantics §4.15.3): returns (new value, expression value).
        let d = if inc { 1 } else { -1 };
        Ok(match v {
            Value::Int(i) => {
                let n = Value::Int(i.wrapping_add(d));
                (Some(n.clone()), if prefix { n } else { v.clone() })
            }
            Value::Real(r) => {
                let n = Value::Real(r + d as f64);
                (Some(n.clone()), if prefix { n } else { v.clone() })
            }
            Value::Big(_) => {
                let n = if inc {
                    operators::add(self, v, &Value::Int(1))?
                } else {
                    operators::sub(&mut self.s.ctx, v, &Value::Int(1))?
                };
                (Some(n.clone()), if prefix { n } else { v.clone() })
            }
            Value::Null => {
                let n = Value::Int(d);
                (Some(n.clone()), if prefix { n } else { Value::Int(0) })
            }
            other => {
                let text = render::export(self, other)?.to_string_lossy();
                let op = if inc { "++" } else { "--" };
                let s = if prefix {
                    format!("{op}{text}")
                } else {
                    format!("{text}{op}")
                };
                log_error(self, ErrorCode::InvalidOperator, &[Value::from(s.as_str())])?;
                (None, Value::Null)
            }
        })
    }

    fn incdec(&mut self, p: &Place, inc: bool, prefix: bool, f: &mut Frame) -> R<Value> {
        if let Place::Index(..) | Place::Member(..) = p {
            let (o, k) = self.place_parts(p, f)?.unwrap_or_default();
            return self.incdec_obj(p, o, k, inc, prefix, f);
        }
        let one = Value::Int(1);
        let step = |vm: &mut Self, v: &Value| -> R<Value> {
            if inc {
                operators::add(vm, v, &one)
            } else {
                operators::sub(&mut vm.s.ctx, v, &one)
            }
        };
        let back = |vm: &mut Self, v: &Value| -> R<Value> {
            if inc {
                operators::sub(&mut vm.s.ctx, v, &one)
            } else {
                operators::add(vm, v, &one)
            }
        };
        match p {
            Place::Local(_, conv) | Place::Global(_, conv) => {
                let old = self.read_place(p, f, None)?;
                if matches!(conv, Conv::Int(_) | Conv::Real(_)) {
                    let new = step(self, &old)?;
                    let new = self.write_simple(p, f, new)?;
                    return Ok(if prefix { new } else { old });
                }
                let new = step(self, &old)?;
                let new = self.write_simple(p, f, new)?;
                if prefix { Ok(new) } else { back(self, &new) }
            }
            Place::ThisField(n) => {
                let old = self.read_place(p, f, None)?;
                let numeric = match &f.this {
                    Value::Instance(i) => {
                        matches!(self.field_conv(i, n), Conv::Int(_) | Conv::Real(_))
                    }
                    _ => false,
                };
                let new = step(self, &old)?;
                let new = self.write_simple(p, f, new)?;
                if prefix || numeric {
                    Ok(if prefix { new } else { old })
                } else {
                    back(self, &new)
                }
            }
            Place::Boxed(_, conv) | Place::Capture(_, conv) => {
                let old = self.read_place(p, f, None)?;
                if matches!(conv, Conv::Int(_) | Conv::Real(_)) {
                    let new = step(self, &old)?;
                    let new = self.write_simple(p, f, new)?;
                    return Ok(if prefix { new } else { old });
                }
                let (new, val) = self.box_step(&old, inc, prefix)?;
                if let Some(n) = new {
                    self.write_simple(p, f, n)?;
                }
                Ok(val)
            }
            Place::Static(c, n) => {
                let old = self.get_static(*c, n, f.class)?;
                let (new, val) = self.box_step(&old, inc, prefix)?;
                if let Some(nv) = new {
                    self.set_static(*c, n, nv)?;
                }
                Ok(val)
            }
            Place::Index(..) | Place::Member(..) => {
                let (o, k) = self.place_parts(p, f)?.unwrap_or_default();
                self.incdec_obj(p, o, k, inc, prefix, f)
            }
            Place::Invalid => Ok(Value::Null),
        }
    }

    /// `o[k]++` / `o.name++` (and the other forms) once the object and the key (the name for a
    /// member) are evaluated.
    fn incdec_obj(
        &mut self,
        p: &Place,
        o: Value,
        k: Value,
        inc: bool,
        prefix: bool,
        f: &mut Frame,
    ) -> R<Value> {
        let one = Value::Int(1);
        let step = |vm: &mut Self, v: &Value| -> R<Value> {
            if inc {
                operators::add(vm, v, &one)
            } else {
                operators::sub(&mut vm.s.ctx, v, &one)
            }
        };
        match p {
            Place::Index(_, _, _, vc) => match &o {
                Value::Legacy(a) => {
                    let key = self.legacy_slot(a, &k)?;
                    let old = a.get(&key).unwrap_or_default();
                    let (new, val) = self.box_step(&old, inc, prefix)?;
                    if let Some(n) = new {
                        a.set_existing(&key, n);
                    }
                    Ok(val)
                }
                Value::Array(a) => {
                    let Some(i) = access::array_write_index(self, a, &k)? else {
                        return Ok(Value::Null);
                    };
                    let old = a.get(i).unwrap_or_default();
                    let new = step(self, &old)?;
                    let new = self.convert_elem(new, vc)?;
                    a.set(i, new.clone());
                    Ok(if prefix { new } else { old })
                }
                Value::Map(m) => {
                    self.s.ctx.charge_unchecked(5);
                    if self.s.ctx.v(5) && self.s.ctx.strict && !m.contains_key(&k) {
                        return Err(RuntimeError::new(ErrorCode::MapKeyNotFound));
                    }
                    let old = m.get(&k).unwrap_or_default();
                    let new = step(self, &old)?;
                    let new = self.convert_elem(new, vc)?;
                    m.insert(k, new.clone())?;
                    Ok(if prefix { new } else { old })
                }
                Value::Object(_) | Value::Instance(_) | Value::Class(_) => {
                    let name = render::to_lstr(self, &k)?.to_string_lossy();
                    self.incdec_member(&o, &name, inc, prefix, f.class)
                }
                _ => {
                    if !self.s.legacy || self.s.ctx.v(3) {
                        log_error(self, ErrorCode::ValueIsNotAnArray, std::slice::from_ref(&o))?;
                    }
                    Ok(Value::Null)
                }
            },
            _ => {
                let name = member_name(p, &k);
                self.incdec_member(&o, &name, inc, prefix, f.class)
            }
        }
    }

    fn incdec_member(
        &mut self,
        o: &Value,
        name: &str,
        inc: bool,
        prefix: bool,
        class: Option<ClassIdx>,
    ) -> R<Value> {
        match o {
            Value::Object(obj) => {
                let lname = LStr::from(name);
                match obj.field(&lname) {
                    None => Err(RuntimeError::new(ErrorCode::UnknownField)),
                    Some(fl) if fl.is_final => {
                        log_error(
                            self,
                            ErrorCode::CannotAssignFinalField,
                            &[Value::from("Object"), Value::from(name)],
                        )?;
                        Ok(Value::Null)
                    }
                    Some(fl) => {
                        let (new, val) = self.box_step(&fl.value, inc, prefix)?;
                        if let Some(n) = new {
                            obj.set(lname, n)?;
                        }
                        Ok(val)
                    }
                }
            }
            Value::Class(c) => {
                if let Some(ci) = Self::class_idx(c) {
                    match self.static_field(ci, name) {
                        Some((dc, j)) => {
                            if !self.static_writable(dc, j, name, class)? {
                                return Ok(Value::Null);
                            }
                            if self.prog.classes[dc].static_fields[j].is_final {
                                return Err(RuntimeError::new(ErrorCode::CannotAssignFinalField));
                            }
                            let old = self.s.classes[dc].statics.borrow()[j].clone();
                            let (new, val) = self.box_step(&old, inc, prefix)?;
                            if let Some(nv) = new {
                                self.set_static(ci, name, nv)?;
                            }
                            Ok(val)
                        }
                        None => Err(RuntimeError::new(ErrorCode::UnknownField)),
                    }
                } else {
                    Ok(Value::Null)
                }
            }
            _ => {
                if self.field_denied(o, name, class)? {
                    return Ok(Value::Null);
                }
                let old = self.get_member(o, name, class)?;
                let new = if inc {
                    operators::add(self, &old, &Value::Int(1))?
                } else {
                    operators::sub(&mut self.s.ctx, &old, &Value::Int(1))?
                };
                let new = self.set_member(o, name, new, class)?;
                Ok(if prefix { new } else { old })
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Expressions

    /// Evaluates an expression: the common nodes here, the others in [`Vm::eval_full`] (kept
    /// out of line so that this recursive function stays small).
    pub(crate) fn eval(&mut self, e: &Expr, f: &mut Frame) -> R<Value> {
        match e {
            Expr::Const(v) => Ok(v.clone()),
            Expr::Local(s) | Expr::Boxed(s) => Ok(f.slots[*s].get()),
            Expr::Global(g) => Ok(self.s.globals[*g].clone()),
            Expr::This => Ok(f.this.clone()),
            Expr::ThisField(n) => self.this_field(e, &f.this, n),
            Expr::Static(c, n) => self.static_read(e, *c, n, f.class),
            Expr::Binary(op, a, b) => {
                let a = self.eval(a, f)?;
                let b = self.eval(b, f)?;
                self.binary(*op, &a, &b)
            }
            Expr::And(a, b) => {
                let a = self.eval(a, f)?;
                if !truthy(&a) {
                    return Ok(Value::Bool(false));
                }
                let b = self.eval(b, f)?;
                Ok(Value::Bool(truthy(&b)))
            }
            Expr::Or(a, b) => {
                let a = self.eval(a, f)?;
                if truthy(&a) {
                    return Ok(Value::Bool(true));
                }
                let b = self.eval(b, f)?;
                Ok(Value::Bool(truthy(&b)))
            }
            Expr::Charge(x, n) => {
                let v = self.eval(x, f)?;
                self.s.ctx.charge(*n)?;
                Ok(v)
            }
            Expr::Assign(p, v) => self.assign(p, v, f),
            Expr::Compound(op, p, v) => self.compound(*op, p, v, f),
            Expr::IncDec { place, inc, prefix } => self.incdec(place, *inc, *prefix, f),
            Expr::Call(callee, args) => self.call(callee, args, f),
            Expr::Index(o, k, _optional, check) => {
                // Oracle: `a?[i]` on null still indexes (and logs VALUE_IS_NOT_AN_ARRAY).
                let o = self.eval(o, f)?;
                let k = self.eval(k, f)?;
                let v = self.index_get(&o, &k, f.class)?;
                if !check.is_none() {
                    return self.read_cast(v, check);
                }
                Ok(v)
            }
            Expr::Member(o, n, optional) => {
                let o = self.eval(o, f)?;
                if *optional && o.is_null() {
                    return Ok(Value::Null);
                }
                self.member_of(e, &o, n, f.class)
            }
            Expr::Cast(x, conv) => {
                let v = self.eval(x, f)?;
                self.convert(v, conv)
            }
            _ => self.eval_full(e, f),
        }
    }

    /// `o.name` read by the member node `e` from code of class `from`: an instance field
    /// through the node's cache entry (as the compiled code's inline caches: same field,
    /// same rights), anything else by [`Vm::get_member`].
    fn member_of(&mut self, e: &Expr, o: &Value, n: &str, from: Option<ClassIdx>) -> R<Value> {
        if let Value::Instance(inst) = o
            && let Some(ci) = Self::class_idx(&inst.class)
        {
            let key = std::ptr::from_ref(e) as usize;
            let at = (key >> 4) % MEMBER_CACHE;
            if let Some((k, c, fr, i, _)) = self.s.member_cache[at]
                && k == key
                && c == ci
                && fr == from
            {
                return Ok(inst.get(i).unwrap_or_default());
            }
            if let Some(i) = self.visible_field(ci, inst, n, from) {
                self.s.member_cache[at] = Some((key, ci, from, i, 0));
                return Ok(inst.get(i).unwrap_or_default());
            }
        }
        self.get_member(o, n, from)
    }

    /// [`Vm::eval`] of any node.
    #[inline(never)]
    fn eval_full(&mut self, e: &Expr, f: &mut Frame) -> R<Value> {
        match e {
            Expr::Const(v) => Ok(v.clone()),
            Expr::BigLit(b) => leekscript_runtime::bigops::make(&mut self.s.ctx, b.clone()),
            Expr::Local(s) | Expr::Boxed(s) => Ok(f.slots[*s].get()),
            Expr::Capture(i) => Ok(f
                .env
                .get(*i)
                .map(|c| c.borrow().clone())
                .unwrap_or_default()),
            Expr::Global(g) => Ok(self.s.globals[*g].clone()),
            Expr::This => Ok(f.this.clone()),
            Expr::Required(x) => match self.eval(x, f)? {
                Value::Null => Err(RuntimeError::with_params(
                    ErrorCode::UnknownField,
                    vec!["null".into()],
                )),
                v => Ok(v),
            },
            Expr::SuperThis => match &f.this {
                Value::Null => Err(RuntimeError::with_params(
                    ErrorCode::ImpossibleCast,
                    vec!["null".into(), "?".into()],
                )),
                v => Ok(v.clone()),
            },
            Expr::ThisField(n) => self.this_field(e, &f.this, n),
            Expr::Static(c, n) => self.static_read(e, *c, n, f.class),
            Expr::FuncValue(i) => Ok(self.named_value(*i)),
            Expr::SystemValue(n) => Ok(self
                .s
                .system_values
                .entry(n)
                .or_insert_with(|| Value::Function(Rc::new(Function::system(n))))
                .clone()),
            Expr::HostValue(h) => Ok(self.host_value(h)),
            Expr::ClassValue(c) => Ok(Value::Class(self.s.classes[*c].clone())),
            Expr::ThisClass(c) => Ok(match &f.this {
                Value::Instance(i) => Value::Class(i.class.clone()),
                _ => Value::Class(self.s.classes[*c].clone()),
            }),
            Expr::BuiltinClass(b) => Ok(Value::Class(self.s.ctx.classes.get(*b))),
            Expr::MethodValue(c, n, is_static) => {
                if *is_static {
                    Ok(self.method_value(*c, n, None, 2, None))
                } else {
                    let this = f.this.clone();
                    Ok(self.method_value(*c, n, Some(this), 0, None))
                }
            }
            Expr::Closure(func, caps) => {
                let env: Vec<Cell> = caps
                    .iter()
                    .map(|c| match c {
                        CapSrc::Slot(s) => match &f.slots[*s] {
                            Slot::Cell(c) => c.clone(),
                            other => {
                                let c = Rc::new(RefCell::new(other.get()));
                                f.slots[*s] = Slot::Cell(c.clone());
                                c
                            }
                        },
                        CapSrc::Capture(i) => f
                            .env
                            .get(*i)
                            .cloned()
                            .unwrap_or_else(|| Rc::new(RefCell::new(Value::Null))),
                    })
                    .collect();
                if self.s.prof.is_some() {
                    self.prof_created(*func);
                }
                let payload = FnPayload::Closure {
                    func: *func,
                    env: Rc::new(env),
                    this: RefCell::new(f.this.clone()),
                    class: f.class,
                };
                Ok(self.new_function(FunctionName::Anonymous, None, payload))
            }
            Expr::Array(items) => {
                let mut vs = Vec::with_capacity(items.len());
                for x in items {
                    vs.push(self.eval(x, f)?);
                }
                let ram = self.s.ctx.ram.clone();
                Ok(Value::Array(Array::from_vec(&ram, vs)?))
            }
            Expr::Map(entries) => {
                let ram = self.s.ctx.ram.clone();
                let m = Map::new(&ram)?;
                for (k, v) in entries {
                    let k = self.eval(k, f)?;
                    let v = self.eval(v, f)?;
                    m.insert(k, v)?;
                }
                Ok(Value::Map(m))
            }
            Expr::Set(items) => {
                let ram = self.s.ctx.ram.clone();
                let s = Set::new(&ram)?;
                for it in items {
                    match it {
                        SetElem::Value(x) => {
                            let v = self.eval(x, f)?;
                            s.insert(v)?;
                        }
                        SetElem::Range(a, b) => {
                            let a = self.eval(a, f)?;
                            let b = self.eval(b, f)?;
                            let a = longint(&mut self.s.ctx, &a)?;
                            let b = longint(&mut self.s.ctx, &b)?;
                            self.s.ctx.charge(1)?;
                            if a <= b {
                                for i in a..=b {
                                    self.s.ctx.charge(1)?;
                                    s.insert(Value::Int(i))?;
                                }
                            } else {
                                let mut i = a;
                                while i >= b {
                                    self.s.ctx.charge(1)?;
                                    s.insert(Value::Int(i))?;
                                    i -= 1;
                                }
                            }
                        }
                    }
                }
                Ok(Value::Set(s))
            }
            Expr::Interval {
                lower,
                upper,
                left_closed,
                right_closed,
                kind,
            } => {
                let lo = match lower {
                    Some(x) => Some(self.eval(x, f)?),
                    None => None,
                };
                let hi = match upper {
                    Some(x) => Some(self.eval(x, f)?),
                    None => None,
                };
                if lower.is_none() && upper.is_none() && *left_closed && *right_closed {
                    self.s.ctx.ram.next_object_id();
                    return Ok(Value::Interval(Rc::new(Interval::empty_real())));
                }
                let int = match kind {
                    IntervalKind::Int => true,
                    IntervalKind::Real => false,
                    IntervalKind::Dynamic => {
                        lo.as_ref().is_none_or(|v| matches!(v, Value::Int(_)))
                            && hi.as_ref().is_none_or(|v| matches!(v, Value::Int(_)))
                            && (lo.is_some() || hi.is_some())
                    }
                };
                let iv = if int {
                    let a = match &lo {
                        Some(v) => longint(&mut self.s.ctx, v)?,
                        None => i64::MIN,
                    };
                    let b = match &hi {
                        Some(v) => longint(&mut self.s.ctx, v)?,
                        None => i64::MAX,
                    };
                    Interval::int(a, b, *left_closed, *right_closed)?
                } else {
                    let a = match &lo {
                        Some(v) => real(&mut self.s.ctx, v)?,
                        None => f64::NEG_INFINITY,
                    };
                    let b = match &hi {
                        Some(v) => real(&mut self.s.ctx, v)?,
                        None => f64::INFINITY,
                    };
                    Interval::real(a, b, *left_closed, *right_closed)?
                };
                self.s.ctx.ram.next_object_id();
                Ok(Value::Interval(Rc::new(iv)))
            }
            Expr::Object(fields) => {
                let ram = self.s.ctx.ram.clone();
                let o = Object::new(&ram)?;
                for (k, x) in fields {
                    let v = self.eval(x, f)?;
                    self.s.ctx.charge(1)?;
                    o.set(LStr::from(k.as_str()), v)?;
                }
                Ok(Value::Object(o))
            }
            Expr::Unary(op, x) => {
                let v = self.eval(x, f)?;
                match op {
                    UnOp::Neg => operators::neg(&mut self.s.ctx, &v),
                    UnOp::Not => Ok(operators::not(&v)),
                    UnOp::BitNot => operators::bit_not(&mut self.s.ctx, &v),
                }
            }
            Expr::Binary(op, a, b) => {
                let a = self.eval(a, f)?;
                let b = self.eval(b, f)?;
                self.binary(*op, &a, &b)
            }
            Expr::And(a, b) => {
                let a = self.eval(a, f)?;
                if !truthy(&a) {
                    return Ok(Value::Bool(false));
                }
                let b = self.eval(b, f)?;
                Ok(Value::Bool(truthy(&b)))
            }
            Expr::Or(a, b) => {
                let a = self.eval(a, f)?;
                if truthy(&a) {
                    return Ok(Value::Bool(true));
                }
                let b = self.eval(b, f)?;
                Ok(Value::Bool(truthy(&b)))
            }
            Expr::Coalesce(a, b) => {
                let a = self.eval(a, f)?;
                if !a.is_null() {
                    return Ok(a);
                }
                self.eval(b, f)
            }
            Expr::Elvis(a, b) => {
                let a = self.eval(a, f)?;
                if truthy(&a) {
                    return Ok(a);
                }
                self.eval(b, f)
            }
            Expr::Ternary(c, a, b) => {
                let c = self.eval(c, f)?;
                if truthy(&c) {
                    self.eval(a, f)
                } else {
                    self.eval(b, f)
                }
            }
            Expr::Charge(x, n) => {
                let v = self.eval(x, f)?;
                self.s.ctx.charge(*n)?;
                Ok(v)
            }
            Expr::Assign(p, v) => self.assign(p, v, f),
            Expr::Compound(op, p, v) => self.compound(*op, p, v, f),
            Expr::CoalesceAssign(p, v) => self.coalesce_assign(p, v, f),
            Expr::IncDec { place, inc, prefix } => self.incdec(place, *inc, *prefix, f),
            Expr::Call(callee, args) => self.call(callee, args, f),
            Expr::Index(o, k, _optional, check) => {
                // Oracle: `a?[i]` on null still indexes (and logs VALUE_IS_NOT_AN_ARRAY).
                let o = self.eval(o, f)?;
                let k = self.eval(k, f)?;
                let v = self.index_get(&o, &k, f.class)?;
                if !check.is_none() {
                    return self.read_cast(v, check);
                }
                Ok(v)
            }
            Expr::Slice(o, s, e, k, optional) => {
                let o = self.eval(o, f)?;
                if *optional && o.is_null() {
                    return Ok(Value::Null);
                }
                let s = match s {
                    Some(x) => self.eval(x, f)?,
                    None => Value::Null,
                };
                let e = match e {
                    Some(x) => self.eval(x, f)?,
                    None => Value::Null,
                };
                let k = match k {
                    Some(x) => self.eval(x, f)?,
                    None => Value::Null,
                };
                access::slice(self, &o, &s, &e, &k)
            }
            Expr::Member(o, n, optional) => {
                let o = self.eval(o, f)?;
                if *optional && o.is_null() {
                    return Ok(Value::Null);
                }
                self.member_of(e, &o, n, f.class)
            }
            Expr::Cast(x, conv) => {
                let v = self.eval(x, f)?;
                self.convert(v, conv)
            }
            Expr::Low64(x) => Ok(match self.eval(x, f)? {
                Value::Big(b) => Value::Int(convert::big_low64(&b.value)),
                v => v,
            }),
            Expr::Unbox(x, conv) => {
                let v = self.eval(x, f)?;
                self.unbox(v, conv)
            }
            Expr::As(x, conv) => {
                let v = self.eval(x, f)?;
                self.convert_at(v, conv, CAST_SITE)
            }
            Expr::ArgCast(x, conv, site) => {
                let v = self.eval(x, f)?;
                self.convert_at(v, conv, i64::from(*site))
            }
            Expr::CheckElem(x, conv) => {
                let v = self.eval(x, f)?;
                self.convert_elem(v, conv)
            }
            Expr::NonNull(x, conv) => {
                let v = self.eval(x, f)?;
                if v.is_null() && !conv.is_none() {
                    let t = match conv {
                        Conv::Int(_) => "integer",
                        Conv::Real(_) => "real",
                        Conv::Bool(_) => "boolean",
                        Conv::Str(_) => "string",
                        Conv::Big(_) => "big_integer",
                        Conv::Array(..) => "Array",
                        Conv::Map(..) => "Map",
                        Conv::Set(..) => "Set",
                        Conv::Interval(_) => "Interval",
                        Conv::Function(_) => "Function",
                        Conv::ClassValue(_) => "Class",
                        _ => "Object",
                    };
                    return Err(RuntimeError::with_params(
                        ErrorCode::ImpossibleCast,
                        vec!["null".into(), t.into()],
                    ));
                }
                Ok(v)
            }
            Expr::IsNullFalse => Ok(Value::Bool(false)),
            Expr::Template(parts) => {
                let mut acc = Value::from("");
                for (i, p) in parts.iter().enumerate() {
                    let v = self.eval(p, f)?;
                    acc = if i == 0 {
                        v
                    } else {
                        operators::add(self, &acc, &v)?
                    };
                }
                Ok(acc)
            }
            Expr::Match(s, arms) => {
                let s = self.eval(s, f)?;
                for (pats, value) in arms {
                    match pats {
                        None => return self.eval(value, f),
                        Some(ps) => {
                            for p in ps {
                                let pv = self.eval(p, f)?;
                                if operators::loose_eq(&mut self.s.ctx, &s, &pv)? {
                                    return self.eval(value, f);
                                }
                            }
                        }
                    }
                }
                Ok(Value::Null)
            }
            Expr::Left(x) => self.eval(x, f),
            Expr::LegacyArray(_)
            | Expr::LegacyMap(_)
            | Expr::Copy(_)
            | Expr::CopyResult(_)
            | Expr::CellReturn(_)
            | Expr::PassReturn(_)
            | Expr::RefArg(_)
            | Expr::Alias(..)
            | Expr::TypedTarget(..) => self.eval_legacy(e, f),
        }
    }

    /// Evaluates the v1–3-only expressions (kept out of [`Vm::eval`] so that the v4/v5 hot
    /// path stays small).
    #[cold]
    #[inline(never)]
    fn eval_legacy(&mut self, e: &Expr, f: &mut Frame) -> R<Value> {
        match e {
            Expr::LegacyArray(items) => {
                let mut vs = Vec::with_capacity(items.len());
                for x in items {
                    vs.push(self.eval(x, f)?);
                }
                Ok(Value::Legacy(legacy::literal(&mut self.s.ctx, vs)?))
            }
            Expr::LegacyMap(entries) => {
                let mut vs = Vec::with_capacity(entries.len());
                for (k, v) in entries {
                    let k = self.eval(k, f)?;
                    let v = self.eval(v, f)?;
                    vs.push((k, v));
                }
                Ok(Value::Legacy(legacy::literal_entries(&mut self.s.ctx, vs)?))
            }
            Expr::Copy(x) => {
                let v = self.eval(x, f)?;
                legacy::v1_copy(&mut self.s.ctx, &v)
            }
            Expr::CopyResult(x) => {
                self.s.ret_cell = false;
                let v = self.eval(x, f)?;
                if std::mem::take(&mut self.s.ret_cell) {
                    legacy::v1_copy(&mut self.s.ctx, &v)
                } else {
                    Ok(v)
                }
            }
            Expr::CellReturn(x) => {
                let v = self.eval(x, f)?;
                self.s.ret_cell_pending = true;
                Ok(v)
            }
            Expr::Alias(p, src) => {
                let cell = match &**p {
                    Place::Boxed(s, _) => match &f.slots[*s] {
                        Slot::Cell(c) => Some(c.clone()),
                        _ => None,
                    },
                    Place::Capture(i, _) => f.env.get(*i).cloned(),
                    _ => None,
                };
                let v = f.slots[*src].get();
                if let Some(c) = cell {
                    *c.borrow_mut() = v.clone();
                    f.slots[*src] = Slot::Cell(c);
                }
                Ok(v)
            }
            Expr::TypedTarget(x, ty) => match self.eval(x, f)? {
                Value::Null => Err(RuntimeError::with_params(
                    ErrorCode::ImpossibleCast,
                    vec!["null".into(), (*ty).into()],
                )),
                v => Ok(v),
            },
            Expr::PassReturn(x) => {
                self.s.ret_cell = false;
                let v = self.eval(x, f)?;
                self.s.ret_cell_pending = std::mem::take(&mut self.s.ret_cell);
                Ok(v)
            }
            Expr::RefArg(p) => Ok(self.ref_arg(p, f)?.0),
            _ => Ok(Value::Null),
        }
    }

    /// Evaluates a v1 argument place: its value and its cell (local slots become cells;
    /// elements of legacy arrays are referenced by key; a missing element or a global has
    /// no shared cell).
    fn ref_arg(&mut self, p: &Place, f: &mut Frame) -> R<(Value, Option<CellRef>)> {
        match p {
            Place::Local(s, _) | Place::Boxed(s, _) => {
                let r = match &f.slots[*s] {
                    Slot::Cell(c) => CellRef::Cell(c.clone()),
                    Slot::Elem(e) => CellRef::Elem(e.0.clone(), e.1.clone()),
                    Slot::Val(v) => {
                        let c = Rc::new(RefCell::new(v.clone()));
                        f.slots[*s] = Slot::Cell(c.clone());
                        CellRef::Cell(c)
                    }
                };
                Ok((f.slots[*s].get(), Some(r)))
            }
            Place::Capture(i, _) => match f.env.get(*i) {
                Some(c) => Ok((c.borrow().clone(), Some(CellRef::Cell(c.clone())))),
                None => Ok((Value::Null, None)),
            },
            Place::Index(o, k, ..) => {
                let o = self.eval(o, f)?;
                let k = self.eval(k, f)?;
                let v = self.index_get(&o, &k, f.class)?;
                if let Value::Legacy(a) = &o {
                    let key = legacy::key(&mut self.s.ctx, &k)?;
                    if a.contains_key(&key) {
                        return Ok((v, Some(CellRef::Elem(a.clone(), key))));
                    }
                }
                Ok((v, Some(CellRef::Detached)))
            }
            other => Ok((self.read_place(other, f, None)?, Some(CellRef::Detached))),
        }
    }

    /// Arguments of a call to user code: in v1, the cells of variable and element arguments
    /// are kept for `@` parameters.
    fn eval_ref_args(
        &mut self,
        args: &[Expr],
        f: &mut Frame,
    ) -> R<(Vec<Value>, Vec<Option<CellRef>>)> {
        let mut out = Vec::with_capacity(args.len());
        let mut refs = Vec::new();
        for (i, a) in args.iter().enumerate() {
            if let Expr::RefArg(p) = a {
                let (v, r) = self.ref_arg(p, f)?;
                out.push(v);
                if r.is_some() {
                    refs.resize(i + 1, None);
                    refs[i] = r;
                }
            } else {
                out.push(self.eval(a, f)?);
            }
        }
        Ok((out, refs))
    }

    fn binary(&mut self, op: BinOp, a: &Value, b: &Value) -> R<Value> {
        let ctx = &mut self.s.ctx;
        Ok(match op {
            BinOp::Add => return operators::add(self, a, b),
            BinOp::Sub => operators::sub(ctx, a, b)?,
            BinOp::Mul => operators::mul(ctx, a, b)?,
            BinOp::Div => operators::div(ctx, a, b)?,
            BinOp::IntDiv => operators::intdiv(ctx, a, b)?,
            BinOp::Mod => operators::rem(ctx, a, b)?,
            BinOp::Pow => operators::pow(ctx, a, b)?,
            BinOp::BitAnd => operators::bit_op(ctx, BitOp::And, a, b)?,
            BinOp::BitOr => operators::bit_op(ctx, BitOp::Or, a, b)?,
            BinOp::BitXor => operators::bit_op(ctx, BitOp::Xor, a, b)?,
            BinOp::Shl => operators::bit_op(ctx, BitOp::Shl, a, b)?,
            BinOp::Shr => operators::bit_op(ctx, BitOp::Shr, a, b)?,
            BinOp::UShr => operators::bit_op(ctx, BitOp::UShr, a, b)?,
            BinOp::Lt => Value::Bool(operators::lt(ctx, a, b)?),
            BinOp::Le => Value::Bool(operators::le(ctx, a, b)?),
            BinOp::Gt => Value::Bool(operators::gt(ctx, a, b)?),
            BinOp::Ge => Value::Bool(operators::ge(ctx, a, b)?),
            BinOp::Eq => Value::Bool(operators::strict_eq(ctx, a, b)?),
            BinOp::Ne => Value::Bool(!operators::strict_eq(ctx, a, b)?),
            BinOp::LooseEq => Value::Bool(operators::loose_eq(ctx, a, b)?),
            BinOp::LooseNe => Value::Bool(!operators::loose_eq(ctx, a, b)?),
            BinOp::DivV1 => return operators::div_v1(self, a, b),
            BinOp::ModV1 => return operators::rem_v1(self, a, b),
            BinOp::Xor => operators::xor(a, b),
            BinOp::In => Value::Bool(operators::contains(self, a, b)?),
            BinOp::NotIn => Value::Bool(!operators::contains(self, a, b)?),
            BinOp::Instanceof => Value::Bool(operators::instance_of(self, a, b)?),
            BinOp::BoxedEq => Value::Bool(boxed_identity(a, b)),
        })
    }

    // -----------------------------------------------------------------------------------------
    // Fields and members

    /// Visibility check of an update (`o.f op= v`, `o.f++`) of an instance field from code of
    /// class `from`: a violation logs PRIVATE/PROTECTED_FIELD once (oracle) and returns `true`.
    fn field_denied(&mut self, o: &Value, name: &str, from: Option<ClassIdx>) -> R<bool> {
        let Value::Instance(inst) = o else {
            return Ok(false);
        };
        let Some((dc, vis)) = Self::class_idx(&inst.class).and_then(|ci| self.field_decl(ci, name))
        else {
            return Ok(false);
        };
        if self.visible(dc, vis, from) {
            return Ok(false);
        }
        let code = if vis == Visibility::Private {
            ErrorCode::PrivateField
        } else {
            ErrorCode::ProtectedField
        };
        log_error(
            self,
            code,
            &[Value::from(&*inst.class.name), Value::from(name)],
        )?;
        Ok(true)
    }

    /// The class declaring instance field `name` (searching from class `c` up) and its
    /// visibility.
    fn field_decl(&self, c: ClassIdx, name: &str) -> Option<(ClassIdx, Visibility)> {
        self.chain(c).into_iter().find_map(|k| {
            self.prog.classes[k]
                .fields
                .iter()
                .find(|x| x.name == name)
                .map(|fd| (k, fd.visibility))
        })
    }

    fn field_index(&self, inst: &Instance, name: &str) -> Option<usize> {
        inst.class.field_index(name)
    }

    /// A field of `this` named inside its class (`name` alone, node `e`): its layout index
    /// through the node's cache entry, as [`Vm::get_field_direct`] finds it.
    fn this_field(&mut self, e: &Expr, this: &Value, name: &str) -> R<Value> {
        if let Value::Instance(inst) = this
            && let Some(ci) = Self::class_idx(&inst.class)
        {
            let key = std::ptr::from_ref(e) as usize;
            let at = (key >> 4) % MEMBER_CACHE;
            if let Some((k, c, None, i, _)) = self.s.member_cache[at]
                && k == key
                && c == ci
            {
                return Ok(inst.get(i).unwrap_or_default());
            }
            return Ok(match self.field_index(inst, name) {
                Some(i) => {
                    self.s.member_cache[at] = Some((key, ci, None, i, 0));
                    inst.get(i).unwrap_or_default()
                }
                None => Value::Null,
            });
        }
        self.get_field_direct(this, name)
    }

    fn get_field_direct(&mut self, this: &Value, name: &str) -> R<Value> {
        match this {
            Value::Instance(i) => match self.field_index(i, name) {
                Some(k) => Ok(i.get(k).unwrap_or_default()),
                None => Ok(Value::Null),
            },
            _ => Ok(Value::Null),
        }
    }

    fn field_conv(&self, inst: &Instance, name: &str) -> Conv {
        let Some(ci) = Self::class_idx(&inst.class) else {
            return Conv::None;
        };
        for c in self.chain_iter(ci) {
            if let Some(f) = self.prog.classes[c].fields.iter().find(|f| f.name == name) {
                return f.conv.clone();
            }
        }
        Conv::None
    }

    /// [`FieldDef::content_conv`] of a field of `inst`.
    fn field_content_conv(&self, inst: &Instance, name: &str) -> Conv {
        let Some(ci) = Self::class_idx(&inst.class) else {
            return Conv::None;
        };
        for c in self.chain_iter(ci) {
            if let Some(f) = self.prog.classes[c].fields.iter().find(|f| f.name == name) {
                return f.content_conv.clone();
            }
        }
        Conv::None
    }

    fn set_field_direct(&mut self, this: &Value, name: &str, v: Value) -> R<Value> {
        match this {
            Value::Instance(i) => match self.field_index(i, name) {
                Some(k) => {
                    let conv = self.field_conv(i, name);
                    let v = self.convert_field(v, &conv)?;
                    i.set(k, v.clone());
                    Ok(v)
                }
                None => Ok(Value::Null),
            },
            _ => Ok(Value::Null),
        }
    }

    /// `C.name` read by node `e` from code of class `from`: the field through the node's
    /// cache entry when [`Vm::get_static`] found it readable, else [`Vm::get_static`].
    fn static_read(
        &mut self,
        e: &Expr,
        c: ClassIdx,
        name: &str,
        from: Option<ClassIdx>,
    ) -> R<Value> {
        let key = std::ptr::from_ref(e) as usize;
        let at = (key >> 4) % MEMBER_CACHE;
        if let Some((k, cc, fr, dc, j)) = self.s.member_cache[at]
            && k == key
            && cc == c
            && fr == from
        {
            return Ok(self.s.classes[dc].statics.borrow()[j].clone());
        }
        if let Some((dc, j)) = self.static_field(c, name) {
            let vis = self.prog.classes[dc].static_fields[j].visibility;
            if self.visible(dc, vis, from) {
                self.s.member_cache[at] = Some((key, c, from, dc, j));
                return Ok(self.s.classes[dc].statics.borrow()[j].clone());
            }
        }
        self.get_static(c, name, from)
    }

    fn get_static(&mut self, c: ClassIdx, name: &str, from: Option<ClassIdx>) -> R<Value> {
        match self.static_field(c, name) {
            Some((dc, j)) => {
                let vis = self.prog.classes[dc].static_fields[j].visibility;
                if !self.visible(dc, vis, from) {
                    let code = if vis == Visibility::Private {
                        ErrorCode::PrivateStaticField
                    } else {
                        ErrorCode::ProtectedStaticField
                    };
                    // Oracle: the declaring class is named.
                    let cname = Value::from(self.prog.classes[dc].name.as_str());
                    log_error(self, code, &[cname, Value::from(name)])?;
                    return Ok(Value::Null);
                }
                Ok(self.s.classes[dc].statics.borrow()[j].clone())
            }
            None => Ok(Value::Null),
        }
    }

    fn set_static(&mut self, c: ClassIdx, name: &str, v: Value) -> R<Value> {
        match self.static_field(c, name) {
            Some((dc, j)) => {
                let conv = self.prog.classes[dc].static_fields[j].conv.clone();
                let v = self.convert_field(v, &conv)?;
                self.s.classes[dc].statics.borrow_mut()[j] = v.clone();
                Ok(v)
            }
            None => Ok(Value::Null),
        }
    }

    /// Whether static field `j` of class `dc` (named `name`) may be written from code of class
    /// `from` through a class value: always in v1–4; in v5 a visibility violation logs
    /// PRIVATE/PROTECTED_STATIC_FIELD (declaring class, field) and the field is left unchanged.
    fn static_writable(
        &mut self,
        dc: ClassIdx,
        j: usize,
        name: &str,
        from: Option<ClassIdx>,
    ) -> R<bool> {
        let vis = self.prog.classes[dc].static_fields[j].visibility;
        if !self.s.ctx.v(5) || self.visible(dc, vis, from) {
            return Ok(true);
        }
        let code = if vis == Visibility::Private {
            ErrorCode::PrivateStaticField
        } else {
            ErrorCode::ProtectedStaticField
        };
        let cname = Value::from(self.prog.classes[dc].name.as_str());
        log_error(self, code, &[cname, Value::from(name)])?;
        Ok(false)
    }

    /// The overloads of a method (all declaring classes of the chain).
    fn overloads(
        &self,
        class: ClassIdx,
        name: &str,
        is_static: bool,
    ) -> Vec<(ClassIdx, MethodDef)> {
        let mut out = Vec::new();
        for c in self.chain_iter(class) {
            let list = if is_static {
                &self.prog.classes[c].static_methods
            } else {
                &self.prog.classes[c].methods
            };
            out.extend(
                list.iter()
                    .filter(|m| m.name == name)
                    .map(|m| (c, m.clone())),
            );
        }
        out
    }

    /// v5: whether some overload of an instance method may be read from `from`; when none
    /// can, logs PROTECTED_METHOD (a protected one was refused) or PRIVATE_METHOD with the
    /// class and the method name.
    fn method_readable(
        &mut self,
        class: ClassIdx,
        name: &str,
        is_static: bool,
        from: Option<ClassIdx>,
    ) -> R<bool> {
        let all = self.overloads(class, name, is_static);
        if all.is_empty()
            || all
                .iter()
                .any(|(c, m)| self.visible(*c, m.visibility, from))
        {
            return Ok(true);
        }
        let code = if all
            .iter()
            .any(|(_, m)| m.visibility == Visibility::Protected)
        {
            ErrorCode::ProtectedMethod
        } else {
            ErrorCode::PrivateMethod
        };
        let cname = Value::from(self.prog.classes[class].name.as_str());
        log_error(self, code, &[cname, Value::from(name)])?;
        Ok(false)
    }

    /// v5: the check mode of a method value read from `from` (checked when one of its
    /// overloads is refused to `from`).
    fn checked_for(
        &self,
        class: ClassIdx,
        name: &str,
        is_static: bool,
        from: Option<ClassIdx>,
    ) -> Checked {
        let refused = self
            .overloads(class, name, is_static)
            .iter()
            .any(|(c, m)| !self.visible(*c, m.visibility, from));
        (self.s.ctx.v(5) && refused).then_some(from)
    }

    /// A checked method value's call: whether `from` may call the overload `m` declared in
    /// `decl`; if not, logs the method error with the declaring class and the overload's
    /// internal name (`<name>_<arity>`).
    fn call_allowed(
        &mut self,
        decl: ClassIdx,
        m: &MethodDef,
        arity: usize,
        is_static: bool,
        from: Option<ClassIdx>,
    ) -> R<bool> {
        if self.visible(decl, m.visibility, from) {
            return Ok(true);
        }
        let code = match (is_static, m.visibility) {
            (false, Visibility::Protected) => ErrorCode::ProtectedMethod,
            (false, _) => ErrorCode::PrivateMethod,
            (true, Visibility::Protected) => ErrorCode::ProtectedStaticMethod,
            (true, _) => ErrorCode::PrivateStaticMethod,
        };
        let cname = Value::from(self.prog.classes[decl].name.as_str());
        let internal = if is_static {
            format!("u_{}_{arity}", m.name)
        } else {
            format!("{}_{arity}", m.name)
        };
        log_error(self, code, &[cname, Value::from(internal.as_str())])?;
        Ok(false)
    }

    /// Visibility of a member declared in `decl` from code of class `from`.
    fn visible(&self, decl: ClassIdx, vis: Visibility, from: Option<ClassIdx>) -> bool {
        match vis {
            Visibility::Public => true,
            Visibility::Private => from == Some(decl),
            Visibility::Protected => from.is_some_and(|f| self.chain(f).contains(&decl)),
        }
    }

    /// The layout index of the field `name` that [`Vm::get_member`] reads on an instance of
    /// user class `ci` from code of class `from`, when the read is allowed (else `None`: the
    /// full read logs or finds no field).
    fn visible_field(
        &mut self,
        ci: ClassIdx,
        inst: &Instance,
        name: &str,
        from: Option<ClassIdx>,
    ) -> Option<usize> {
        if name == "class" {
            return None;
        }
        let (c, j, k) = self.field_slot(ci, inst, name)?;
        let vis = self.prog.classes[c].fields[j].visibility;
        self.visible(c, vis, from).then_some(k)
    }

    /// The declaration of the field `name` of an instance of user class `ci` (the most
    /// derived one: declaring class and index among its fields) and its layout index, through
    /// a small cache by class and name (an entry is used only when its field has this name).
    fn field_slot(
        &mut self,
        ci: ClassIdx,
        inst: &Instance,
        name: &str,
    ) -> Option<(ClassIdx, usize, usize)> {
        let prog = self.prog;
        let at = ((name.as_ptr() as usize >> 3)
            ^ name.len().wrapping_mul(0x9E37)
            ^ ci.wrapping_mul(0x85EB))
            % FIELD_CACHE;
        if let Some((cci, c, j, k)) = self.s.field_cache[at]
            && cci == ci
            && prog.classes[c].fields[j].name == name
        {
            return Some((c, j, k));
        }
        for c in self.chain_iter(ci) {
            if let Some(j) = prog.classes[c].fields.iter().position(|x| x.name == name) {
                let k = self.field_index(inst, name).unwrap_or(0);
                self.s.field_cache[at] = Some((ci, c, j, k));
                return Some((c, j, k));
            }
        }
        None
    }

    fn get_member(&mut self, o: &Value, name: &str, from: Option<ClassIdx>) -> R<Value> {
        if name == "class" {
            return Ok(Value::Class(self.s.ctx.classes.class_of(o)));
        }
        match o {
            Value::Instance(inst) => {
                let Some(ci) = Self::class_idx(&inst.class) else {
                    return Ok(Value::Null);
                };
                // Field lookup (most derived declaration).
                if let Some((c, j, k)) = self.field_slot(ci, inst, name) {
                    let vis = self.prog.classes[c].fields[j].visibility;
                    if !self.visible(c, vis, from) {
                        let code = if vis == Visibility::Private {
                            ErrorCode::PrivateField
                        } else {
                            ErrorCode::ProtectedField
                        };
                        let cname = Value::from(&*inst.class.name);
                        log_error(self, code, &[cname, Value::from(name)])?;
                        return Ok(Value::Null);
                    }
                    return Ok(inst.get(k).unwrap_or_default());
                }
                if self.has_method(ci, name, false) {
                    // v5: read with the reader's rights (none of the overloads readable: logged,
                    // null), then each call checks the overload it picks.
                    let checked = if self.s.ctx.v(5) {
                        if !self.method_readable(ci, name, false, from)? {
                            return Ok(Value::Null);
                        }
                        Some(from)
                    } else {
                        None
                    };
                    return Ok(self.method_value(ci, name, Some(o.clone()), 0, checked));
                }
                log_error(
                    self,
                    ErrorCode::UnknownField,
                    &[o.clone(), Value::from(name)],
                )?;
                Ok(Value::Null)
            }
            Value::Object(obj) => access::object_get(self, obj, &LStr::from(name)),
            Value::Class(c) => self.class_member(c, name, from),
            _ => {
                // v5: a method of a built-in value read as a value is not supported; log.
                log_error(
                    self,
                    ErrorCode::UnknownField,
                    &[o.clone(), Value::from(name)],
                )?;
                Ok(Value::Null)
            }
        }
    }

    fn class_member(&mut self, c: &Rc<ClassDef>, name: &str, from: Option<ClassIdx>) -> R<Value> {
        let ram = self.s.ctx.ram.clone();
        let legacy_lists = self.s.legacy;
        let names = |ctx: &mut Ctx, list: Vec<String>| -> R<Value> {
            let vs = list.into_iter().map(|s| Value::from(s.as_str())).collect();
            // Legacy spec §5.9.3: v2–3 name lists are legacy arrays (built like literals).
            if legacy_lists {
                return Ok(Value::Legacy(legacy::literal(ctx, vs)?));
            }
            Ok(Value::Array(Array::from_vec(&ram, vs)?))
        };
        match name {
            "name" => return Ok(Value::from(&*c.name)),
            "super" => {
                return Ok(match &c.parent {
                    Some(p) if c.builtin.is_none() || p.builtin.is_some() => {
                        Value::Class(p.clone())
                    }
                    _ => Value::Null,
                });
            }
            // v5, read from outside the class: the public members, and the protected ones from
            // a descendant; until v4 (and from the class itself) all of them.
            "fields" | "staticFields" | "methods" | "staticMethods"
                if self.s.ctx.v(5)
                    && let Some(ci) = Self::class_idx(c)
                    && from != Some(ci) =>
            {
                let descendant = from.is_some_and(|f| self.chain(f).contains(&ci));
                let visible = |v: Visibility| {
                    v == Visibility::Public || (descendant && v == Visibility::Protected)
                };
                let class = &self.prog.classes[ci];
                let list: Vec<String> = match name {
                    "fields" => class
                        .fields
                        .iter()
                        .filter(|f| visible(f.visibility))
                        .map(|f| f.name.clone())
                        .collect(),
                    "staticFields" => class
                        .static_fields
                        .iter()
                        .filter(|f| visible(f.visibility))
                        .map(|f| f.name.clone())
                        .collect(),
                    _ => {
                        let statics = name == "staticMethods";
                        let mut chain = self.chain(ci);
                        chain.reverse();
                        let methods = |k: usize| {
                            let c = &self.prog.classes[k];
                            if statics {
                                &c.static_methods
                            } else {
                                &c.methods
                            }
                        };
                        let mut out = Vec::new();
                        for &k in &chain {
                            for m in methods(k) {
                                // A name is listed when one of its overloads is visible.
                                let shown = chain.iter().any(|&j| {
                                    methods(j)
                                        .iter()
                                        .any(|o| o.name == m.name && visible(o.visibility))
                                });
                                if shown {
                                    out.push(m.name.clone());
                                }
                            }
                        }
                        out
                    }
                };
                return names(&mut self.s.ctx, list);
            }
            "fields" => {
                return names(
                    &mut self.s.ctx,
                    c.fields.iter().map(|f| f.name.to_string()).collect(),
                );
            }
            "staticFields" => {
                return names(
                    &mut self.s.ctx,
                    c.static_fields.iter().map(|f| f.name.to_string()).collect(),
                );
            }
            "methods" | "staticMethods" if Self::class_idx(c).is_some() => {
                let ci = Self::class_idx(c).unwrap_or(0);
                let mut chain = self.chain(ci);
                chain.reverse();
                let mut out = Vec::new();
                for k in chain {
                    let list = if name == "methods" {
                        &self.prog.classes[k].methods
                    } else {
                        &self.prog.classes[k].static_methods
                    };
                    out.extend(list.iter().map(|m| m.name.clone()));
                }
                return names(&mut self.s.ctx, out);
            }
            "methods" => {
                return names(
                    &mut self.s.ctx,
                    c.methods.iter().map(|m| m.to_string()).collect(),
                );
            }
            "staticMethods" => {
                return names(
                    &mut self.s.ctx,
                    c.static_methods.iter().map(|m| m.to_string()).collect(),
                );
            }
            _ => {}
        }
        if let Some(b) = c.builtin {
            match (b, name) {
                (BuiltinClass::Integer, "MIN_VALUE") => return Ok(Value::Int(i64::MIN)),
                (BuiltinClass::Integer, "MAX_VALUE") => return Ok(Value::Int(i64::MAX)),
                (BuiltinClass::Real, "MIN_VALUE") => return Ok(Value::Real(f64::from_bits(1))),
                (BuiltinClass::Real, "MAX_VALUE") => return Ok(Value::Real(f64::MAX)),
                (BuiltinClass::Math, "PI") => return Ok(Value::Real(std::f64::consts::PI)),
                (BuiltinClass::Math, "E") => return Ok(Value::Real(std::f64::consts::E)),
                (BuiltinClass::Math, "Infinity") => return Ok(Value::Real(f64::INFINITY)),
                _ => {}
            }
            if self.s.ctx.v(5)
                && let Some(def) = stdlib::lookup_static(b.name(), name, 5)
            {
                return Ok(Value::Function(Rc::new(Function::system(def.name))));
            }
            log_error(
                self,
                ErrorCode::UnknownField,
                &[Value::Class(c.clone()), Value::from(name)],
            )?;
            return Ok(Value::Null);
        }
        let Some(ci) = Self::class_idx(c) else {
            return Ok(Value::Null);
        };
        if let Some((dc, j)) = self.static_field(ci, name) {
            let fd = &self.prog.classes[dc].static_fields[j];
            if !self.visible(dc, fd.visibility, from) {
                let code = if fd.visibility == Visibility::Private {
                    ErrorCode::PrivateStaticField
                } else {
                    ErrorCode::ProtectedStaticField
                };
                let cname = Value::from(self.prog.classes[dc].name.as_str());
                log_error(self, code, &[cname, Value::from(name)])?;
                return Ok(Value::Null);
            }
            return Ok(self.s.classes[dc].statics.borrow()[j].clone());
        }
        // v5: a form that checks each call when the reader may not use every overload.
        if self.has_method(ci, name, true) {
            let checked = self.checked_for(ci, name, true, from);
            return Ok(self.method_value(ci, name, None, 2, checked));
        }
        if self.has_method(ci, name, false) {
            if self.s.ctx.v(5) && !self.method_readable(ci, name, false, from)? {
                return Ok(Value::Null);
            }
            let checked = self.checked_for(ci, name, false, from);
            return Ok(self.method_value(ci, name, None, 1, checked));
        }
        log_error(
            self,
            ErrorCode::UnknownField,
            &[Value::Class(c.clone()), Value::from(name)],
        )?;
        Ok(Value::Null)
    }

    fn set_member(&mut self, o: &Value, name: &str, v: Value, from: Option<ClassIdx>) -> R<Value> {
        match o {
            Value::Instance(inst) => {
                let Some(ci) = Self::class_idx(&inst.class) else {
                    return Ok(Value::Null);
                };
                let prog = self.prog;
                if let Some((c, j, k)) = self.field_slot(ci, inst, name) {
                    let fd = &prog.classes[c].fields[j];
                    if fd.is_final && !(self.s.in_ctor && from == Some(c)) {
                        log_error(
                            self,
                            ErrorCode::CannotAssignFinalField,
                            &[Value::from(&*inst.class.name), Value::from(name)],
                        )?;
                        return Ok(Value::Null);
                    }
                    if !self.visible(c, fd.visibility, from) {
                        let code = if fd.visibility == Visibility::Private {
                            ErrorCode::PrivateField
                        } else {
                            ErrorCode::ProtectedField
                        };
                        log_error(
                            self,
                            code,
                            &[Value::from(&*inst.class.name), Value::from(name)],
                        )?;
                        return Ok(Value::Null);
                    }
                    let conv = &fd.conv;
                    let null = v.is_null();
                    let container = matches!(conv, Conv::Array(..) | Conv::Map(..) | Conv::Set(..));
                    let v = match self.convert_field(v, conv) {
                        Ok(v) => v,
                        Err(e) if e.code == ErrorCode::ImpossibleCast && !null && !container => {
                            let params: Vec<Value> =
                                e.params.iter().map(|p| Value::from(p.as_str())).collect();
                            log_error(self, ErrorCode::ImpossibleCast, &params)?;
                            return Ok(Value::Null);
                        }
                        Err(e) => return Err(e),
                    };
                    inst.set(k, v.clone());
                    return Ok(v);
                }
                log_error(
                    self,
                    ErrorCode::UnknownField,
                    &[o.clone(), Value::from(name)],
                )?;
                Ok(Value::Null)
            }
            Value::Object(obj) => access::object_set(self, obj, LStr::from(name), v),
            Value::Class(c) => {
                let Some(ci) = Self::class_idx(c) else {
                    return Ok(Value::Null);
                };
                match self.static_field(ci, name) {
                    Some((dc, j)) => {
                        let fd = &self.prog.classes[dc].static_fields[j];
                        if fd.is_final {
                            return Err(RuntimeError::new(ErrorCode::CannotAssignFinalField));
                        }
                        if !self.static_writable(dc, j, name, from)? {
                            return Ok(Value::Null);
                        }
                        self.set_static(ci, name, v)
                    }
                    None => {
                        log_error(
                            self,
                            ErrorCode::UnknownField,
                            &[o.clone(), Value::from(name)],
                        )?;
                        Ok(Value::Null)
                    }
                }
            }
            _ => {
                log_error(
                    self,
                    ErrorCode::UnknownField,
                    &[o.clone(), Value::from(name)],
                )?;
                Ok(Value::Null)
            }
        }
    }

    fn index_get(&mut self, o: &Value, k: &Value, from: Option<ClassIdx>) -> R<Value> {
        match o {
            // Dynamic `[]` on instances and class values: `C(1)`.
            Value::Instance(_) | Value::Class(_) => {
                self.s.ctx.charge(1)?;
                let name = render::to_lstr(self, k)?.to_string_lossy();
                // Oracle: `[]` on an instance reads its fields and methods only; anything
                // else is null (v2) or `VALUE_IS_NOT_AN_ARRAY` (v3+).
                if let Value::Instance(inst) = o
                    && self.field_index(inst, &name).is_none()
                    && !Self::class_idx(&inst.class)
                        .is_some_and(|c| self.has_method(c, &name, false))
                {
                    if self.s.ctx.v(3) {
                        log_error(self, ErrorCode::ValueIsNotAnArray, std::slice::from_ref(o))?;
                    }
                    return Ok(Value::Null);
                }
                // Until v4, brackets on a class value read with the class's own rights
                // (`A['s']` reads a private static field); v5 with the caller's.
                let from = match o {
                    Value::Class(c) if !self.s.ctx.v(5) => Self::class_idx(c).or(from),
                    _ => from,
                };
                self.get_member(o, &name, from)
            }
            // Oracle: a missing key reads null even in v5 strict mode (`m[k] ?? d` works);
            // only compound assignments fail with MAP_KEY_NOT_FOUND.
            Value::Map(m) => {
                self.s.ctx.charge_unchecked(2);
                Ok(m.get(k).unwrap_or_default())
            }
            Value::Interval(iv) => {
                // Spec §7.4 (Open): indexing an interval reads its i-th element.
                let n = longint(&mut self.s.ctx, k)?;
                match iv.bounds {
                    Bounds::Int(..) => Ok(iv
                        .first_int()
                        .map_or(Value::Null, |f0| Value::Int(f0.wrapping_add(n)))),
                    Bounds::Real(a, _) => Ok(Value::Real(a + n as f64)),
                }
            }
            _ => access::index_get(self, o, k),
        }
    }

    fn index_set(&mut self, o: &Value, k: &Value, v: Value, from: Option<ClassIdx>) -> R<Value> {
        match o {
            Value::Array(a) => access::array_set(self, a, k, v),
            Value::Legacy(a) => legacy::set(&mut self.s.ctx, a, k, v),
            Value::Map(m) => access::map_set(self, m, k.clone(), v),
            // Oracle: `o[k] = v` only pays the field creation (`test['a'] = 8` costs 2).
            Value::Object(obj) => {
                let name = render::to_lstr(self, k)?;
                access::object_set(self, obj, name, v)
            }
            // Oracle: writes through `[]` on instances and class values are not charged
            // (only reads are).
            Value::Instance(_) | Value::Class(_) => {
                let name = render::to_lstr(self, k)?.to_string_lossy();
                self.set_member(o, &name, v, from)
            }
            // Oracle: an element write on a non-container logs in every version (only reads
            // and updates are silent in v1–2).
            _ => {
                log_error(self, ErrorCode::ValueIsNotAnArray, std::slice::from_ref(o))?;
                Ok(Value::Null)
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Calls

    fn eval_args(&mut self, args: &[Expr], f: &mut Frame) -> R<Vec<Value>> {
        let mut out = self.arg_buffer(args.len());
        for a in args {
            out.push(self.eval(a, f)?);
        }
        Ok(out)
    }

    fn call(&mut self, callee: &Callee, args: &[Expr], f: &mut Frame) -> R<Value> {
        if self.s.v1 {
            return self.call_v1(callee, args, f);
        }
        let (pre, pre2) = match callee {
            Callee::Value(x) => (self.eval(x, f)?, Value::Null),
            Callee::Method(o, _, _, optional, _) => {
                let o = self.eval(o, f)?;
                if *optional && o.is_null() {
                    return Ok(Value::Null);
                }
                (o, Value::Null)
            }
            Callee::Index(o, k) => {
                let o = self.eval(o, f)?;
                let k = self.eval(k, f)?;
                (o, k)
            }
            _ => (Value::Null, Value::Null),
        };
        let args = self.eval_args(args, f)?;
        self.call_dispatch(callee, pre, pre2, args, f)
    }

    /// v1 calls: the cells of variable and element arguments are kept for `@` parameters.
    #[cold]
    #[inline(never)]
    fn call_v1(&mut self, callee: &Callee, args: &[Expr], f: &mut Frame) -> R<Value> {
        match callee {
            Callee::User(func) => {
                let (args, refs) = self.eval_ref_args(args, f)?;
                self.s.arg_refs = refs;
                self.invoke(*func, args, Value::Null, None, self.s.no_env.clone(), true)
            }
            Callee::Value(x) => {
                let v = self.eval(x, f)?;
                let (args, refs) = self.eval_ref_args(args, f)?;
                self.s.arg_refs = refs;
                let r = self.call_value(&v, args);
                self.s.arg_refs.clear();
                r
            }
            Callee::Index(o, k) => {
                let o = self.eval(o, f)?;
                let k = self.eval(k, f)?;
                let reflective = usize::from(matches!(o, Value::Instance(_)));
                let (args, refs) = self.eval_ref_args(args, f)?;
                self.s.arg_refs = refs;
                self.s.reflective += reflective;
                let r = self.call_index(&o, &k, args, f.class);
                self.s.reflective -= reflective;
                self.s.arg_refs.clear();
                r
            }
            Callee::Method(o, _, _, optional, _) => {
                let o = self.eval(o, f)?;
                if *optional && o.is_null() {
                    return Ok(Value::Null);
                }
                let args = self.eval_args(args, f)?;
                self.call_dispatch(callee, o, Value::Null, args, f)
            }
            _ => {
                let args = self.eval_args(args, f)?;
                self.call_dispatch(callee, Value::Null, Value::Null, args, f)
            }
        }
    }

    /// A call (versions 2+, and v1 callees without reference arguments) once the callee's
    /// parts and the arguments are evaluated: `pre` is the called value (`Callee::Value`), the
    /// receiver (`Callee::Method`, not null when `?.`) or the object (`Callee::Index`, `pre2`
    /// being the key).
    fn call_dispatch(
        &mut self,
        callee: &Callee,
        pre: Value,
        pre2: Value,
        args: Vec<Value>,
        f: &mut Frame,
    ) -> R<Value> {
        match callee {
            Callee::User(func) => {
                let env = self.s.no_env.clone();
                let r = self.invoke(*func, args, Value::Null, None, env, true);
                discard(pre);
                discard(pre2);
                r
            }
            Callee::Overloads(cases) => {
                let func = pick_overload(cases, &args);
                let env = self.s.no_env.clone();
                let r = self.invoke(func, args, Value::Null, None, env, true);
                discard(pre);
                discard(pre2);
                r
            }
            Callee::System(def) | Callee::Namespace(def) => {
                let r = self.call_system(def, &args);
                self.recycle_args(args);
                r
            }
            Callee::Host(id) => {
                let r = self.call_host(*id, &args);
                self.recycle_args(args);
                r
            }
            Callee::Value(_) => self.call_value(&pre, args),
            Callee::Method(_, name, resolved, _, dynamic) => {
                let o = pre;
                self.s.static_method = *resolved;
                let reflective = *dynamic && matches!(o, Value::Instance(_));
                self.s.reflective += usize::from(reflective);
                let r = self.call_method(&o, name, args, f.class, *dynamic);
                self.s.reflective -= usize::from(reflective);
                r
            }
            Callee::ThisMethod(c, name) => match self.this_method(&f.this, *c, name, args.len()) {
                Some((func, this, dc)) => {
                    self.invoke(func, args, this, Some(dc), self.s.no_env.clone(), true)
                }
                None => Ok(Value::Null),
            },
            Callee::SuperMethod(c, name) => {
                let Some(p) = self.prog.classes[*c].parent else {
                    return Ok(Value::Null);
                };
                let is_static = !matches!(f.this, Value::Instance(_));
                match self.find_method(p, name, args.len(), is_static) {
                    Some((dc, m)) => {
                        let this = f.this.clone();
                        self.invoke(m.func, args, this, Some(dc), self.s.no_env.clone(), true)
                    }
                    None if (name == "keys" || name == "values") && args.is_empty() => {
                        let this = f.this.clone();
                        self.call_method(&this, name, args, f.class, false)
                    }
                    None => {
                        let pname = Value::from(self.prog.classes[p].name.as_str());
                        let sig = method_sig(name, args.len());
                        log_error(
                            self,
                            ErrorCode::UnknownMethod,
                            &[pname, Value::from(sig.as_str())],
                        )?;
                        Ok(Value::Null)
                    }
                }
            }
            Callee::Static(c, name) => self.call_static(*c, name, args, f.class),
            Callee::ThisClassStatic(c, name) => {
                let ci = match &f.this {
                    Value::Instance(i) => Self::class_idx(&i.class).unwrap_or(*c),
                    _ => *c,
                };
                self.call_static(ci, name, args, f.class)
            }
            Callee::Index(..) => {
                let (o, k) = (pre, pre2);
                let reflective = usize::from(matches!(o, Value::Instance(_)));
                self.s.reflective += reflective;
                let r = self.call_index(&o, &k, args, f.class);
                self.s.reflective -= reflective;
                match r {
                    // Oracle (bcc97d9): `o['m']()` on an object swallows a Java exception.
                    Err(e) if reflective == 1 && e.host_exception => Ok(Value::Null),
                    r => r,
                }
            }
            Callee::SuperCtor(c) => {
                let Some(p) = self.prog.classes[*c].parent else {
                    return Ok(Value::Null);
                };
                let this = f.this.clone();
                self.run_constructor(p, &this, args)?;
                Ok(Value::Null)
            }
            Callee::New(c) => self.construct(*c, args),
            Callee::NewBuiltin(b) => self.construct_builtin(*b, args),
        }
    }

    /// `o.name(args)` (`Callee::Method`, `resolved` and `dynamic` its flags) when `o` is an
    /// instance of a user class with a method `name` for that many arguments, the arguments
    /// in a slice (as [`Vm::invoke_from`]): what dispatching the call and
    /// [`Vm::call_method`] do; `None` (nothing done) for any other call.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn instance_method_from(
        &mut self,
        o: &Value,
        name: &str,
        resolved: bool,
        dynamic: bool,
        args: &mut [Value],
        from: Option<ClassIdx>,
        site: Option<&backend::MemberCache>,
    ) -> Option<R<Value>> {
        let Value::Instance(inst) = o else {
            return None;
        };
        let ci = Self::class_idx(&inst.class)?;
        // The call site's cache: the receiver's class, the declaring class and the method's
        // index there (what the search finds for this class).
        let (dc, i) = match site.and_then(std::cell::Cell::get) {
            Some((k, Some(dc), i)) if k == ci => (dc, i),
            _ => {
                let (dc, i) = self.find_method_at(ci, name, args.len(), false, true)?;
                if let Some(site) = site {
                    site.set(Some((ci, Some(dc), i)));
                }
                (dc, i)
            }
        };
        let prog: &'p Program = self.prog;
        let m = &prog.classes[dc].methods[i];
        self.s.static_method = resolved;
        self.s.reflective += usize::from(dynamic);
        let r = if self.visible(dc, m.visibility, from) {
            let env = self.s.no_env.clone();
            match self.invoke_from(m.func, args, o.clone(), Some(dc), env, true) {
                Err(e) if dynamic && e.host_exception => {
                    let params: Vec<Value> =
                        e.params.iter().map(|p| Value::from(p.as_str())).collect();
                    log_error(self, e.code, &params).map(|()| Value::Null)
                }
                r => r,
            }
        } else {
            let code = if m.visibility == Visibility::Private {
                ErrorCode::PrivateMethod
            } else {
                ErrorCode::ProtectedMethod
            };
            // Oracle: the receiver's class, not the declaring one.
            let cname = Value::from(&*inst.class.name);
            log_error(self, code, &[cname, Value::from(name)]).map(|()| Value::Null)
        };
        self.s.reflective -= usize::from(dynamic);
        Some(r)
    }

    /// The target of `m(…)` inside class `c` (`Callee::ThisMethod`) with `n` arguments: an
    /// instance method of `this` (virtual), else a static method of the class, else one of
    /// its instance methods; with the `this` it runs with and its declaring class.
    pub(crate) fn this_method(
        &mut self,
        this: &Value,
        c: ClassIdx,
        name: &str,
        n: usize,
    ) -> Option<(FuncIdx, Value, ClassIdx)> {
        if let Value::Instance(inst) = this
            && let Some(ci) = Self::class_idx(&inst.class)
            && let Some((dc, m)) = self.find_method_in(ci, name, n, false, true)
        {
            return Some((m.func, this.clone(), dc));
        }
        if let Some((dc, m)) = self.find_method_in(c, name, n, true, true) {
            return Some((m.func, Value::Null, dc));
        }
        if let Some((dc, m)) = self.find_method_in(c, name, n, false, true) {
            return Some((m.func, this.clone(), dc));
        }
        None
    }

    /// [`Vm::this_method`] through the call site's cache `site`: the class of `this`
    /// (`usize::MAX`: not an instance of a user class), the declaring class and the method's
    /// function and kind (`func << 2 | kind`: 0 an instance method of `this`, 1 a static
    /// method of the class, 2 one of its instance methods).
    pub(crate) fn this_method_at(
        &mut self,
        site: &backend::MemberCache,
        this: &Value,
        c: ClassIdx,
        name: &str,
        n: usize,
    ) -> Option<(FuncIdx, Value, ClassIdx)> {
        let key = match this {
            Value::Instance(inst) => Self::class_idx(&inst.class).unwrap_or(usize::MAX),
            _ => usize::MAX,
        };
        let (func, kind, dc) = match site.get() {
            Some((k, Some(dc), w)) if k == key => (w >> 2, w & 3, dc),
            _ => {
                let found = if key != usize::MAX
                    && let Some((dc, m)) = self.find_method_in(key, name, n, false, true)
                {
                    (m.func, 0, dc)
                } else if let Some((dc, m)) = self.find_method_in(c, name, n, true, true) {
                    (m.func, 1, dc)
                } else if let Some((dc, m)) = self.find_method_in(c, name, n, false, true) {
                    (m.func, 2, dc)
                } else {
                    return None;
                };
                site.set(Some((key, Some(found.2), found.0 << 2 | found.1)));
                found
            }
        };
        let this = if kind == 1 { Value::Null } else { this.clone() };
        Some((func, this, dc))
    }

    /// `o[name](args)`: method lookup by name and argument count on objects and instances
    /// (`C(1)`), falling back to a field holding a function.
    fn call_index(
        &mut self,
        o: &Value,
        k: &Value,
        args: Vec<Value>,
        from: Option<ClassIdx>,
    ) -> R<Value> {
        match o {
            Value::Instance(inst) => {
                self.s.ctx.charge(1)?;
                let name = render::to_lstr(self, k)?.to_string_lossy();
                let n = args.len();
                let ci = Self::class_idx(&inst.class).unwrap_or(0);
                if let Some((dc, m)) = self.find_method(ci, &name, n, false) {
                    // v5: the rights of `o.name(args)` (the declaring class decides).
                    if self.s.ctx.v(5) && !self.visible(dc, m.visibility, from) {
                        let code = if m.visibility == Visibility::Protected {
                            ErrorCode::ProtectedMethod
                        } else {
                            ErrorCode::PrivateMethod
                        };
                        let cname = Value::from(&*inst.class.name);
                        log_error(self, code, &[cname, Value::from(name.as_str())])?;
                        return Ok(Value::Null);
                    }
                    return self.invoke(
                        m.func,
                        args,
                        o.clone(),
                        Some(dc),
                        self.s.no_env.clone(),
                        true,
                    );
                }
                if self.field_index(inst, &name).is_some() {
                    let v = self.get_member(o, &name, from)?;
                    if v.is_null() {
                        return Ok(Value::Null);
                    }
                    return self.call_value(&v, args);
                }
                let sig = method_sig(&name, n);
                log_error(
                    self,
                    ErrorCode::UnknownMethod,
                    &[Value::from(&*inst.class.name), Value::from(sig.as_str())],
                )?;
                Ok(Value::Null)
            }
            Value::Object(obj) => {
                self.s.ctx.charge(1)?;
                let name = render::to_lstr(self, k)?;
                match obj.get(&name) {
                    Some(v) => self.call_value(&v, args),
                    None => {
                        let sig = method_sig(&name.to_string_lossy(), args.len());
                        log_error(
                            self,
                            ErrorCode::UnknownMethod,
                            &[Value::from("Object"), Value::from(sig.as_str())],
                        )?;
                        Ok(Value::Null)
                    }
                }
            }
            _ => {
                let _ = from;
                let v = self.index_get(o, k, from)?;
                self.call_value(&v, args)
            }
        }
    }

    fn call_system(&mut self, def: &FnDef, args: &[Value]) -> R<Value> {
        let imp = if self.s.legacy && def.legacy.is_some() {
            def.legacy
        } else {
            def.imp
        };
        let r = match imp {
            Some(imp) => imp(self, args),
            None => Ok(Value::Null),
        };
        // A callback's cell return does not make the library result a cell.
        self.s.ret_cell = false;
        r
    }

    /// The static method `C.name(…)` (`Callee::Static`) with `n` arguments calls from code of
    /// class `from` when it is visible there, and its declaring class: what
    /// [`Vm::call_static`] invokes (`None`: anything else, which it does in full).
    pub(crate) fn static_method(
        &mut self,
        c: ClassIdx,
        name: &str,
        n: usize,
        from: Option<ClassIdx>,
    ) -> Option<(FuncIdx, ClassIdx)> {
        let (dc, m) = self.find_method_in(c, name, n, true, true)?;
        self.visible(dc, m.visibility, from).then_some((m.func, dc))
    }

    fn call_static(
        &mut self,
        c: ClassIdx,
        name: &str,
        args: Vec<Value>,
        from: Option<ClassIdx>,
    ) -> R<Value> {
        if let Some(op) = name.strip_prefix("#java:") {
            // v2–4 Java name collisions (lowering `JavaShadow`).
            let _ = op;
            return Err(RuntimeError::new(ErrorCode::UnknownError));
        }
        if let Some(op) = name.strip_prefix('#') {
            return self.enum_call(c, op, args);
        }
        let n = args.len();
        if let Some((dc, m)) = self.find_method(c, name, n, true) {
            if !self.visible(dc, m.visibility, from) {
                let code = if m.visibility == Visibility::Private {
                    ErrorCode::PrivateMethod
                } else {
                    ErrorCode::ProtectedMethod
                };
                let cname = Value::from(self.prog.classes[c].name.as_str());
                log_error(self, code, &[cname, Value::from(name)])?;
                return Ok(Value::Null);
            }
            return self.invoke(
                m.func,
                args,
                Value::Null,
                Some(dc),
                self.s.no_env.clone(),
                true,
            );
        }
        if let Some((dc, j)) = self.static_field(c, name) {
            // Oracle: calling a static field's function through the class costs `C(1)`.
            self.s.ctx.charge(1)?;
            let v = self.s.classes[dc].statics.borrow()[j].clone();
            return self.call_value(&v, args);
        }
        let cname = Value::from(self.prog.classes[c].name.as_str());
        let sig = method_sig(name, n);
        log_error(
            self,
            ErrorCode::UnknownStaticMethod,
            &[cname, Value::from(sig.as_str())],
        )?;
        Ok(Value::Null)
    }

    /// The v5 enum API, lowered to `Callee::Static(enum, "#op")`: `values`, `fromValue`,
    /// `fromName`, `nameOf` (static); `name`, `ordinal` and `m:<method>` on a value (the first
    /// argument; `ENUM_UNKNOWN_VALUE` when it is none of the constants); `is` (`instanceof`).
    fn enum_call(&mut self, c: ClassIdx, op: &str, args: Vec<Value>) -> R<Value> {
        let consts: Vec<(Rc<str>, Value)> = self.prog.classes[c]
            .static_fields
            .iter()
            .filter_map(|f| Some((Rc::from(f.name.as_str()), f.constant.clone()?)))
            .collect();
        let same = |a: &Value, b: &Value| match (a, b) {
            (Value::Int(x), Value::Int(y)) => x == y,
            (Value::Str(x), Value::Str(y)) => x == y,
            _ => false,
        };
        let arg = args.first().cloned().unwrap_or_default();
        let position = |v: &Value| consts.iter().position(|(_, k)| same(k, v));
        match op {
            "values" => {
                self.s.ctx.charge(consts.len() as i64)?;
                let ram = self.s.ctx.ram.clone();
                let vs = consts.iter().map(|(_, v)| v.clone()).collect();
                Ok(Value::Array(Array::from_vec(&ram, vs)?))
            }
            "fromValue" => {
                self.s.ctx.charge(1)?;
                Ok(position(&arg).map_or(Value::Null, |i| consts[i].1.clone()))
            }
            "fromName" => {
                self.s.ctx.charge(1)?;
                let found = match &arg {
                    Value::Str(s) => consts
                        .iter()
                        .find(|(n, _)| s.to_string_lossy() == **n)
                        .map(|(_, v)| v.clone()),
                    _ => None,
                };
                Ok(found.unwrap_or(Value::Null))
            }
            "nameOf" => {
                self.s.ctx.charge(1)?;
                Ok(position(&arg).map_or(Value::Null, |i| Value::from(&*consts[i].0)))
            }
            "is" => {
                self.s.ctx.charge(1)?;
                Ok(Value::Bool(position(&arg).is_some()))
            }
            _ => {
                self.s.ctx.charge(1)?;
                let Some(i) = position(&arg) else {
                    return Err(RuntimeError::new(ErrorCode::EnumUnknownValue));
                };
                match op {
                    "name" => Ok(Value::from(&*consts[i].0)),
                    "ordinal" => Ok(Value::Int(i as i64)),
                    _ => {
                        let method = op.strip_prefix("m:").unwrap_or(op);
                        let mut args = args;
                        let this = args.remove(0);
                        let n = args.len();
                        match self.find_method(c, method, n, false) {
                            Some((dc, m)) => self.invoke(
                                m.func,
                                args,
                                this,
                                Some(dc),
                                self.s.no_env.clone(),
                                true,
                            ),
                            None => Ok(Value::Null),
                        }
                    }
                }
            }
        }
    }

    /// `o.name(args)`; `dynamic` when the receiver is not statically an instance of a user
    /// class: a host exception raised by the method is then logged and the call yields null
    /// (semantics §6.5).
    fn call_method(
        &mut self,
        o: &Value,
        name: &str,
        args: Vec<Value>,
        from: Option<ClassIdx>,
        dynamic: bool,
    ) -> R<Value> {
        let n = args.len();
        match o {
            Value::Instance(inst) => {
                let Some(ci) = Self::class_idx(&inst.class) else {
                    return Ok(Value::Null);
                };
                if let Some((dc, m)) = self.find_method(ci, name, n, false) {
                    if !self.visible(dc, m.visibility, from) {
                        let code = if m.visibility == Visibility::Private {
                            ErrorCode::PrivateMethod
                        } else {
                            ErrorCode::ProtectedMethod
                        };
                        // Oracle: the receiver's class, not the declaring one.
                        let cname = Value::from(&*inst.class.name);
                        log_error(self, code, &[cname, Value::from(name)])?;
                        return Ok(Value::Null);
                    }
                    let r = self.invoke(
                        m.func,
                        args,
                        o.clone(),
                        Some(dc),
                        self.s.no_env.clone(),
                        true,
                    );
                    return match r {
                        Err(e) if dynamic && e.host_exception => {
                            let params: Vec<Value> =
                                e.params.iter().map(|p| Value::from(p.as_str())).collect();
                            log_error(self, e.code, &params)?;
                            Ok(Value::Null)
                        }
                        r => r,
                    };
                }
                if let Some(k) = self.field_index(inst, name) {
                    let v = inst.get(k).unwrap_or_default();
                    return self.call_value(&v, args);
                }
                // Oracle: v2–3 instances only have `keys()`, a legacy array charged
                // `C(1 + n)` without element creations.
                if (name == "keys" || (name == "values" && !self.s.legacy)) && n == 0 {
                    let mut fields = inst.class.all_fields();
                    // v5: `keys()` lists the fields readable from outside (public), even when
                    // called from the class (the method does not know its caller).
                    if name == "keys" && self.s.ctx.v(5) {
                        fields.retain(|f| f.visibility == Visibility::Public);
                    }
                    self.s.ctx.charge(1 + fields.len() as i64)?;
                    let vs: Vec<Value> = if name == "keys" {
                        fields.iter().map(|f| Value::from(&*f.name)).collect()
                    } else {
                        inst.values()
                    };
                    let ram = self.s.ctx.ram.clone();
                    if self.s.legacy {
                        let a = LegacyArray::new(&ram)?;
                        for v in vs {
                            a.push_raw(v)?;
                        }
                        return Ok(Value::Legacy(a));
                    }
                    return Ok(Value::Array(Array::from_vec(&ram, vs)?));
                }
                if self.has_method(ci, name, false) {
                    let cname = Value::from(&*inst.class.name);
                    let sig = method_sig(name, n);
                    log_error(
                        self,
                        ErrorCode::UnknownMethod,
                        &[cname, Value::from(sig.as_str())],
                    )?;
                    return Ok(Value::Null);
                }
                log_error(
                    self,
                    ErrorCode::UnknownField,
                    &[o.clone(), Value::from(name)],
                )?;
                Ok(Value::Null)
            }
            Value::Object(obj)
                if (name == "keys" || name == "values")
                    && n == 0
                    && !obj.has(&LStr::from(name)) =>
            {
                let fields = obj.fields();
                // Legacy spec §5.9.3: v2–3 only pay the legacy element creations.
                if !self.s.legacy {
                    self.s.ctx.charge(1 + fields.len() as i64)?;
                }
                let vs = fields
                    .into_iter()
                    .map(|(k, f)| {
                        if name == "keys" {
                            Value::Str(k)
                        } else {
                            f.value
                        }
                    })
                    .collect();
                if self.s.legacy {
                    return legacy::build(&mut self.s.ctx, vs);
                }
                let ram = self.s.ctx.ram.clone();
                Ok(Value::Array(Array::from_vec(&ram, vs)?))
            }
            Value::Object(obj) => match obj.get(&LStr::from(name)) {
                Some(v) => self.call_value(&v, args),
                None => {
                    let sig = method_sig(name, n);
                    log_error(
                        self,
                        ErrorCode::UnknownMethod,
                        &[Value::from("Object"), Value::from(sig.as_str())],
                    )?;
                    Ok(Value::Null)
                }
            },
            Value::Class(c) => {
                if let Some(ci) = Self::class_idx(c) {
                    self.s.ctx.charge(1)?;
                    return self.call_static(ci, name, args, from);
                }
                // v5 namespace call through a built-in class value.
                if let Some(b) = c.builtin
                    && self.s.ctx.v(5)
                    && let Some(def) = stdlib::lookup_static(b.name(), name, 5)
                {
                    self.s.ctx.charge(def.cost - 1)?;
                    return self.call_system(def, &args);
                }
                log_error(
                    self,
                    ErrorCode::UnknownStaticMethod,
                    &[o.clone(), Value::from(name)],
                )?;
                Ok(Value::Null)
            }
            _ => {
                if self.s.ctx.v(5)
                    && let Some(r) = Receiver::of(o)
                    && let Some(def) = stdlib::lookup_method(r, name, 5)
                {
                    if !std::mem::take(&mut self.s.static_method) {
                        self.s.ctx.charge(def.cost - 1)?;
                    }
                    if !dynamic_args_fit(def.name, &args) {
                        log_error(
                            self,
                            ErrorCode::UnknownField,
                            &[o.clone(), Value::from(name)],
                        )?;
                        return Ok(Value::Null);
                    }
                    let mut full = Vec::with_capacity(n + 1);
                    full.push(o.clone());
                    full.extend(args);
                    return self.call_system(def, &full);
                }
                log_error(
                    self,
                    ErrorCode::UnknownField,
                    &[o.clone(), Value::from(name)],
                )?;
                Ok(Value::Null)
            }
        }
    }

    /// Calls a function value (semantics §6.5.3).
    pub(crate) fn call_value(&mut self, v: &Value, args: Vec<Value>) -> R<Value> {
        match v {
            Value::Function(func) => {
                if let FunctionName::System(name) = func.name {
                    self.s.arg_refs.clear();
                    let r = stdlib::call_value(self, name, &args);
                    self.s.ret_cell = false;
                    return r;
                }
                let Some(payload) = func
                    .payload
                    .as_ref()
                    .and_then(|p| p.downcast_ref::<FnPayload>())
                else {
                    return Ok(Value::Null);
                };
                match payload {
                    FnPayload::Closure {
                        func: fi,
                        env,
                        this,
                        class,
                    } => {
                        let (fi, env, this, class) =
                            (*fi, env.clone(), this.borrow().clone(), *class);
                        self.invoke(fi, args, this, class, env, false)
                    }
                    FnPayload::Bound {
                        class,
                        name,
                        checked,
                    } => {
                        let receiver = func.receiver.clone().unwrap_or_default();
                        let ci = match &receiver {
                            Value::Instance(i) => Self::class_idx(&i.class).unwrap_or(*class),
                            _ => *class,
                        };
                        let (name, checked) = (name.clone(), *checked);
                        match self.find_method_loose(ci, &name, args.len(), false) {
                            Some((dc, m)) => {
                                let mut args = args;
                                args.truncate(m.max);
                                if let Some(from) = checked
                                    && !self.call_allowed(dc, m, args.len(), false, from)?
                                {
                                    return Ok(Value::Null);
                                }
                                self.invoke(
                                    m.func,
                                    args,
                                    receiver,
                                    Some(dc),
                                    self.s.no_env.clone(),
                                    false,
                                )
                            }
                            None => Ok(Value::Null),
                        }
                    }
                    FnPayload::Unbound {
                        class,
                        name,
                        checked,
                    } => {
                        let mut args = args;
                        if args.is_empty() {
                            return Ok(Value::Null);
                        }
                        let receiver = args.remove(0);
                        let (class, name, checked) = (*class, name.clone(), *checked);
                        let ci = match &receiver {
                            Value::Instance(i) => Self::class_idx(&i.class).unwrap_or(class),
                            _ => class,
                        };
                        match self.find_method(ci, &name, args.len(), false) {
                            Some((dc, m))
                                if checked
                                    .is_some_and(|from| !self.visible(dc, m.visibility, from)) =>
                            {
                                let from = checked.flatten();
                                self.call_allowed(dc, m, args.len(), false, from)?;
                                Ok(Value::Null)
                            }
                            Some((dc, m)) => self.invoke(
                                m.func,
                                args,
                                receiver,
                                Some(dc),
                                self.s.no_env.clone(),
                                false,
                            ),
                            None => {
                                let sig = method_sig(&name, args.len());
                                log_error(
                                    self,
                                    ErrorCode::UnknownMethod,
                                    &[v.clone(), Value::from(sig.as_str())],
                                )?;
                                Ok(Value::Null)
                            }
                        }
                    }
                    FnPayload::Host(h) => {
                        let h = h.clone();
                        self.s.arg_refs.clear();
                        self.s.ctx.charge(h.cost)?;
                        if args.len() < h.min {
                            return Ok(Value::Null);
                        }
                        let mut args = args;
                        args.truncate(h.max);
                        self.call_host(h.id, &args)
                    }
                    FnPayload::Static {
                        class,
                        name,
                        checked,
                    } => {
                        let (class, name, checked) = (*class, name.clone(), *checked);
                        match self.find_method_loose(class, &name, args.len(), true) {
                            Some((dc, m)) => {
                                let mut args = args;
                                args.truncate(m.max);
                                if let Some(from) = checked
                                    && !self.call_allowed(dc, m, args.len(), true, from)?
                                {
                                    return Ok(Value::Null);
                                }
                                self.invoke(
                                    m.func,
                                    args,
                                    Value::Null,
                                    Some(dc),
                                    self.s.no_env.clone(),
                                    false,
                                )
                            }
                            None => Ok(Value::Null),
                        }
                    }
                }
            }
            Value::Class(c) => match Self::class_idx(c) {
                Some(ci) => self.construct(ci, args),
                None => match c.builtin {
                    Some(b) => self.construct_builtin(b, args),
                    None => Ok(Value::Null),
                },
            },
            other => {
                log_error(
                    self,
                    ErrorCode::CanNotExecuteValue,
                    std::slice::from_ref(other),
                )?;
                Ok(Value::Null)
            }
        }
    }

    /// Invokes a function body. `direct`: called by name (typed arguments converted; missing
    /// arguments get their default expressions).
    fn invoke(
        &mut self,
        fi: FuncIdx,
        mut args: Vec<Value>,
        this: Value,
        class: Option<ClassIdx>,
        env: Rc<Vec<Cell>>,
        direct: bool,
    ) -> R<Value> {
        let r = self.invoke_from(fi, &mut args, this, class, env, direct);
        self.recycle_args(args);
        r
    }

    /// [`Vm::invoke`] with the arguments in a slice: they are moved out of it, and the extra
    /// ones are dropped at the end of the call (last first, as [`Vm::recycle_args`] does);
    /// after an error, what is left is the caller's to drop.
    #[inline(always)]
    pub(crate) fn invoke_from(
        &mut self,
        fi: FuncIdx,
        args: &mut [Value],
        this: Value,
        class: Option<ClassIdx>,
        env: Rc<Vec<Cell>>,
        direct: bool,
    ) -> R<Value> {
        // A compiled body called with all its arguments (no default evaluated in the frame).
        if let Some(b) = self.backend
            && let Some(lay) = b.layout(fi)
            && args.len() >= lay.param_temps.len()
            && !self.s.v1
        {
            return self.invoke_compiled(fi, b, lay, args, this, class, env, direct);
        }
        self.invoke_interpreted(fi, args, this, class, env, direct)
    }

    /// [`Vm::invoke_from`] of an interpreted body (or of a compiled one missing arguments).
    #[inline(never)]
    fn invoke_interpreted(
        &mut self,
        fi: FuncIdx,
        args: &mut [Value],
        this: Value,
        class: Option<ClassIdx>,
        env: Rc<Vec<Cell>>,
        direct: bool,
    ) -> R<Value> {
        let prog = self.prog;
        let func = &prog.funcs[fi];
        if self.s.depth >= self.s.max_depth {
            // Under a reflective call the reference's JVM error escapes its handlers.
            if self.s.reflective > 0 {
                return Err(RuntimeError::with_params(
                    ErrorCode::UnknownError,
                    vec!["java.lang.StackOverflowError".to_owned()],
                ));
            }
            return Err(RuntimeError::new(ErrorCode::Stackoverflow));
        }
        let mut frame = self.new_frame(func.slots, env, this, class);
        let refs = if self.s.v1 {
            std::mem::take(&mut self.s.arg_refs)
        } else {
            Vec::new()
        };
        if self.s.legacy && direct {
            self.legacy_array_params(func, args)?;
        }
        // The arguments are moved out one by one (the extra ones are dropped at the end).
        let mut taken = 0;
        let mut next_arg = |args: &mut [Value]| {
            let v = args.get_mut(taken).map(std::mem::take);
            taken += 1;
            v
        };
        for (pi, p) in func.params.iter().enumerate() {
            // Legacy spec §4.2 / §7.1: every v1 parameter is a cell (`C(1)`); a plain one
            // receives a copy, an `@` one aliases the caller's cell (free) when there is one.
            if self.s.v1
                && let Some(v) = next_arg(args)
            {
                let r = refs.get(pi).cloned().flatten();
                let named = func.kind == FuncKind::Named;
                self.bind_v1_param(&mut frame, p, v, r, named, direct)?;
                continue;
            }
            let v = match next_arg(args) {
                Some(v) => {
                    let v = if direct {
                        self.convert_arg(v, &p.conv, pi as i64)?
                    } else {
                        self.cast_arg(v, &p.conv, pi as i64)?
                    };
                    if p.copy {
                        // `@p`: shallow copy of the argument (semantics §2.10.3).
                        self.charge(1)?;
                        operators::clone_value(&mut self.s.ctx, &v, 1)?
                    } else {
                        v
                    }
                }
                None => match &p.default {
                    Some((d, cost)) if func.kind != FuncKind::Lambda => {
                        // v1: every parameter is a cell, defaults included.
                        if p.boxed || self.s.v1 {
                            self.charge(1)?;
                            // Oracle: a method's captured default costs one more.
                            if func.kind == FuncKind::Method {
                                self.charge(1)?;
                            }
                        }
                        let v = self.eval(d, &mut frame)?;
                        // Oracle: the default's static cost is charged after its conversion
                        // (a failing conversion does not charge it). v1 does not convert
                        // defaults, nor a literal `null` one (oracle).
                        let v = if self.s.v1 || matches!(d, Expr::Const(Value::Null)) {
                            v
                        } else {
                            self.convert_at(v, &p.conv, pi as i64)?
                        };
                        if direct {
                            self.charge(*cost)?;
                        }
                        if p.boxed {
                            frame.slots[p.slot] = Slot::Cell(Rc::new(RefCell::new(v)));
                        } else {
                            frame.slots[p.slot] = Slot::Val(v);
                        }
                        continue;
                    }
                    // A literal `null` default leaves the parameter null.
                    Some((Expr::Const(Value::Null), _)) => Value::Null,
                    _ => self.type_default(&p.conv, false)?,
                },
            };
            if p.boxed {
                self.charge(1)?;
                frame.slots[p.slot] = Slot::Cell(Rc::new(RefCell::new(v)));
            } else {
                if self.s.v1 {
                    self.charge(1)?;
                }
                set_slot(&mut frame.slots[p.slot], Slot::Val(v));
            }
        }
        if matches!(func.kind, FuncKind::Named | FuncKind::Lambda) {
            self.charge(1)?;
        }
        self.s.depth += 1;
        let ctor = std::mem::take(&mut self.s.pending_ctor);
        let saved_ctor = std::mem::replace(&mut self.s.in_ctor, ctor);
        // Deep LeekScript recursion: grow the native stack on demand (bounded by the
        // `max_depth` limit, after which STACKOVERFLOW is raised).
        self.s.lines.push((0, 0));
        if self.s.prof.is_some() {
            self.prof_enter(fi);
        }
        let (r, kept) = self.with_stack(|vm| vm.run_any(fi, &mut frame));
        self.leave_frame(r.is_err());
        self.s.in_ctor = saved_ctor;
        self.s.depth -= 1;
        if self.s.v1 {
            self.s.ret_cell = std::mem::take(&mut self.s.ret_cell_pending);
        }
        let out = match r {
            Err(e) => Err(e),
            Ok(Flow::Return(v)) => self.convert_ret(v, &func.ret),
            Ok(_) => {
                let d = func.ret_default.clone();
                match &func.ret {
                    Conv::Array(false, _) | Conv::Map(false, ..) | Conv::Set(false, _) => {
                        let conv = func.ret.clone();
                        self.type_default(&conv, false)
                    }
                    _ => Ok(d),
                }
            }
        };
        // Dropped as at the end of the call: the extra arguments, then the frame.
        for v in args.iter_mut().rev() {
            if !v.is_null() {
                discard(std::mem::take(v));
            }
        }
        drop(refs);
        if let Some((temps, iters, keep)) = kept {
            self.give_temps(temps, iters, keep);
        }
        self.free_frame(frame);
        out
    }

    /// [`Vm::invoke_from`] of a compiled body (layout `lay`) with an argument for every
    /// parameter: the same steps, charges and drops, but the parameters the body reads from
    /// temporaries are bound straight into them, the frame only has the slots the body uses,
    /// and the body's own locals stay in its temporaries until the frame is freed.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn invoke_compiled(
        &mut self,
        fi: FuncIdx,
        b: &dyn backend::Backend,
        lay: &backend::BodyLayout,
        args: &mut [Value],
        this: Value,
        class: Option<ClassIdx>,
        env: Rc<Vec<Cell>>,
        direct: bool,
    ) -> R<Value> {
        if self.s.depth >= self.s.max_depth {
            return Err(self.stack_overflow());
        }
        let slots = lay.frame_slots();
        let mut frame = if slots == 0 {
            Frame {
                slots: Vec::new(),
                env,
                this,
                class,
            }
        } else {
            self.compiled_frame(slots, env, this, class)
        };
        let (mut temps, mut iters) = self.take_temps(lay);
        if self.s.legacy && direct {
            self.legacy_array_params(&self.prog.funcs[fi], args)?;
        }
        if lay.plain {
            // The body's temporaries are null before it runs.
            for pi in 0..lay.param_temps.len() {
                let v = std::mem::take(&mut args[pi]);
                // A value the conversion keeps as it is skips it.
                let accept = lay.param_accept[pi];
                let v = if accept == backend::ACCEPT_ANY
                    || accept == v.tag()
                    || (direct && self.keeps(&self.prog.funcs[fi].params[pi].conv, &v))
                {
                    v
                } else {
                    self.convert_param(fi, pi, v, direct)?
                };
                discard(std::mem::replace(
                    &mut temps[lay.param_temps[pi] as usize],
                    v,
                ));
            }
        } else {
            self.bind_params(fi, lay, args, &mut frame, &mut temps, direct)?;
        }
        if lay.entry_charge {
            self.s.ctx.ops.charge(1)?;
        }
        self.s.depth += 1;
        let ctor = std::mem::take(&mut self.s.pending_ctor);
        let saved_ctor = std::mem::replace(&mut self.s.in_ctor, ctor);
        self.s.lines.push((0, 0));
        let r = if stack_address() >= self.s.stack_fast {
            self.run_compiled(fi, b, lay, &mut frame, &mut temps, &mut iters)
        } else {
            self.grow_stack(|vm| vm.run_compiled(fi, b, lay, &mut frame, &mut temps, &mut iters))
        };
        if r.is_err() {
            self.leave_frame(true);
        } else {
            self.s.lines.pop();
        }
        self.s.in_ctor = saved_ctor;
        self.s.depth -= 1;
        let out = match r {
            Ok(Flow::Return(v))
                if lay.ret_accept == backend::ACCEPT_ANY
                    || lay.ret_accept == v.tag()
                    || self.keeps(&self.prog.funcs[fi].ret, &v) =>
            {
                Ok(v)
            }
            r => self.compiled_result(fi, r),
        };
        // Dropped as at the end of the call: the extra arguments, then the frame (the locals
        // the body kept in its temporaries, then its slots).
        for v in args.iter_mut().rev() {
            if !v.is_null() {
                discard(std::mem::take(v));
            }
        }
        self.give_temps(temps, iters, lay.keep);
        if slots == 0 {
            // No slot buffer (nothing to free): only `this` and the environment to drop.
            let Frame {
                slots, env, this, ..
            } = frame;
            std::mem::forget(slots);
            drop(env);
            discard(this);
        } else {
            self.free_frame(frame);
        }
        out
    }

    /// Whether [`Vm::convert_at`] keeps `v` as it is for `conv` (the cases of
    /// [`Vm::convert_other`] that return the value with no check and no log; a container
    /// of the kind only before v5, which checks the content). Further cases than the tags of
    /// [`backend::BodyLayout`], for the calls of compiled bodies.
    #[inline(always)]
    fn keeps(&self, conv: &Conv, v: &Value) -> bool {
        match (conv, v) {
            (Conv::None | Conv::Null | Conv::Union(..), _)
            | (Conv::Int(_), Value::Int(_))
            | (Conv::Real(_), Value::Real(_))
            | (Conv::Bool(_), Value::Bool(_))
            | (Conv::Big(_), Value::Big(_))
            | (Conv::Str(_), Value::Str(_))
            | (Conv::Array(..), Value::Legacy(_))
            | (Conv::Interval(_), Value::Interval(_))
            | (Conv::Object(_), Value::Object(_) | Value::Instance(_))
            | (Conv::Function(_), Value::Function(_) | Value::Class(_))
            | (Conv::ClassValue(_), Value::Class(_)) => true,
            (
                Conv::Int(nullable)
                | Conv::Real(nullable)
                | Conv::Bool(nullable)
                | Conv::Big(nullable),
                Value::Null,
            ) => *nullable,
            (_, Value::Null) => true,
            (Conv::Array(..), Value::Array(_))
            | (Conv::Map(..), Value::Map(_))
            | (Conv::Set(..), Value::Set(_)) => !self.s.ctx.v(5),
            (Conv::Instance(_, c), Value::Instance(i)) => {
                i.class.is_subclass_of(&self.s.classes[*c])
            }
            _ => false,
        }
    }

    /// `STACKOVERFLOW` (under a reflective call the reference's JVM error escapes its
    /// handlers).
    #[cold]
    #[inline(never)]
    fn stack_overflow(&self) -> RuntimeError {
        if self.s.reflective > 0 {
            return RuntimeError::with_params(
                ErrorCode::UnknownError,
                vec!["java.lang.StackOverflowError".to_owned()],
            );
        }
        RuntimeError::new(ErrorCode::Stackoverflow)
    }

    /// The conversion of argument `pi` of a call into compiled body `fi` when it may change
    /// the value.
    #[inline(never)]
    fn convert_param(&mut self, fi: FuncIdx, pi: usize, v: Value, direct: bool) -> R<Value> {
        let conv = &self.prog.funcs[fi].params[pi].conv;
        if direct {
            self.convert_arg(v, conv, pi as i64)
        } else {
            self.cast_arg(v, conv, pi as i64)
        }
    }

    /// Binds the parameters of a call into compiled body `fi` that are not all plain
    /// (`@` copies, cells, slots left in the frame).
    #[inline(never)]
    fn bind_params(
        &mut self,
        fi: FuncIdx,
        lay: &backend::BodyLayout,
        args: &mut [Value],
        frame: &mut Frame,
        temps: &mut [Value],
        direct: bool,
    ) -> R<()> {
        let prog = self.prog;
        for (pi, p) in prog.funcs[fi].params.iter().enumerate() {
            let v = std::mem::take(&mut args[pi]);
            // A value the conversion keeps as it is skips it.
            let accept = lay.param_accept[pi];
            let v = if accept == backend::ACCEPT_ANY || accept == v.tag() {
                v
            } else {
                self.convert_param(fi, pi, v, direct)?
            };
            let v = if p.copy {
                // `@p`: shallow copy of the argument (semantics §2.10.3).
                self.charge(1)?;
                operators::clone_value(&mut self.s.ctx, &v, 1)?
            } else {
                v
            };
            if p.boxed {
                self.charge(1)?;
                frame.slots[p.slot] = Slot::Cell(Rc::new(RefCell::new(v)));
            } else {
                match lay.param_temps[pi] {
                    backend::NO_TEMP => set_slot(&mut frame.slots[p.slot], Slot::Val(v)),
                    // The body's temporaries are null before it runs.
                    t => temps[t as usize] = v,
                }
            }
        }
        Ok(())
    }

    /// The result of a call into compiled body `fi` once it ended with `r`, unless it
    /// returned a value its conversion keeps.
    #[inline(never)]
    fn compiled_result(&mut self, fi: FuncIdx, r: R<Flow>) -> R<Value> {
        let func = &self.prog.funcs[fi];
        match r {
            Err(e) => Err(e),
            Ok(Flow::Return(v)) => self.convert_ret(v, &func.ret),
            Ok(_) => {
                let d = func.ret_default.clone();
                match &func.ret {
                    Conv::Array(false, _) | Conv::Map(false, ..) | Conv::Set(false, _) => {
                        let conv = func.ret.clone();
                        self.type_default(&conv, false)
                    }
                    _ => Ok(d),
                }
            }
        }
    }

    /// Legacy spec §5.10: a wrong argument for an `Array` parameter logs and an empty legacy
    /// array is substituted.
    #[cold]
    #[inline(never)]
    fn legacy_array_params(&mut self, func: &Func, args: &mut [Value]) -> R<()> {
        for (pi, p) in func.params.iter().enumerate() {
            if let (Conv::Array(..), Some(v)) = (&p.conv, args.get(pi))
                && !matches!(v, Value::Legacy(_) | Value::Null)
            {
                let v = v.clone();
                stdlib::wrong_argument(self, pi, &v, "Array (V1-3)")?;
                args[pi] = legacy::empty(&mut self.s.ctx)?;
            }
        }
        Ok(())
    }

    /// Binds a v1 parameter (legacy spec §4.2, §7.1): every parameter is a cell (`C(1)`);
    /// an `@` parameter aliases the caller's cell (free) when there is one; a plain one
    /// receives a copy — a named function copies every argument, an anonymous one only an
    /// argument read from a cell (oracle: `f([1, 2, 3])` costs no copy through a lambda).
    #[cold]
    #[inline(never)]
    fn bind_v1_param(
        &mut self,
        frame: &mut Frame,
        p: &Param,
        v: Value,
        r: Option<CellRef>,
        named: bool,
        direct: bool,
    ) -> R<()> {
        if p.by_ref {
            match r {
                Some(CellRef::Cell(c)) => frame.slots[p.slot] = Slot::Cell(c),
                Some(CellRef::Elem(a, k)) => frame.slots[p.slot] = Slot::Elem(Rc::new((a, k))),
                Some(CellRef::Detached) | None => {
                    self.charge(1)?;
                    let v = self.convert(v, &p.conv)?;
                    frame.slots[p.slot] = Slot::Cell(Rc::new(RefCell::new(v)));
                }
            }
            return Ok(());
        }
        let v = if direct {
            self.convert(v, &p.conv)?
        } else {
            self.cast_arg(v, &p.conv, 0)?
        };
        let v = if named || r.is_some() {
            legacy::v1_copy(&mut self.s.ctx, &v)?
        } else {
            v
        };
        self.charge(1)?;
        frame.slots[p.slot] = if p.boxed {
            Slot::Cell(Rc::new(RefCell::new(v)))
        } else {
            Slot::Val(v)
        };
        Ok(())
    }

    /// Argument cast for calls through a value (semantics §6.5.3: a Java cast).
    fn cast_arg(&mut self, v: Value, conv: &Conv, site: i64) -> R<Value> {
        match (conv, &v) {
            (Conv::None, _) => Ok(v),
            (Conv::Int(_), Value::Int(_)) | (Conv::Real(_), Value::Real(_)) => Ok(v),
            // Oracle: a plain cast — `null` passes, another kind fails without a log.
            (Conv::Array(..) | Conv::Map(..) | Conv::Set(..), Value::Null) => Ok(v),
            (Conv::Array(..), Value::Array(_) | Value::Legacy(_))
            | (Conv::Map(..), Value::Map(_))
            | (Conv::Set(..), Value::Set(_)) => self.convert_at(v, conv, site),
            (Conv::Array(..) | Conv::Map(..) | Conv::Set(..), _) => {
                let name = conv_name(conv, &self.prog.classes).unwrap_or_default();
                Err(fatal_cast(&v, &name))
            }
            _ => self.convert_at(v, conv, site),
        }
    }

    // -----------------------------------------------------------------------------------------
    // Construction

    fn construct_builtin(&mut self, b: BuiltinClass, args: Vec<Value>) -> R<Value> {
        let ram = self.s.ctx.ram.clone();
        Ok(match b {
            // v5 `new Array(n[, value])` (LeekScript 7872cfc): n cells of `value` (null).
            BuiltinClass::Array if self.s.ctx.v(5) && matches!(args.len(), 1 | 2) => {
                return self.sized_array(args);
            }
            BuiltinClass::Null => Value::Null,
            BuiltinClass::Boolean => Value::Bool(false),
            BuiltinClass::Integer => Value::Int(0),
            BuiltinClass::Real | BuiltinClass::Number => Value::Real(0.0),
            BuiltinClass::String => Value::from(""),
            BuiltinClass::Array if self.s.legacy => Value::Legacy(LegacyArray::new(&ram)?),
            BuiltinClass::Array => Value::Array(Array::new(&ram)?),
            BuiltinClass::Map => Value::Map(Map::new(&ram)?),
            BuiltinClass::Set => Value::Set(Set::new(&ram)?),
            BuiltinClass::Object => Value::Object(Object::new(&ram)?),
            BuiltinClass::BigInteger => {
                leekscript_runtime::bigops::make(&mut self.s.ctx, 0.into())?
            }
            BuiltinClass::Interval => {
                self.s.ctx.ram.next_object_id();
                Value::Interval(Rc::new(Interval::empty_real()))
            }
            other => {
                let cv = Value::Class(self.s.ctx.classes.get(other));
                log_error(self, ErrorCode::UnknownConstructor, &[cv, Value::Int(0)])?;
                Value::Null
            }
        })
    }

    /// v5 `new Array(n[, value])`: an empty array filled like `fill(a, value, n)` (same
    /// charge, RAM and errors: a negative `n` gives `[]`, beyond the int range
    /// `OUT_OF_MEMORY`); `n` is converted like an `integer` slot, `null` refused.
    fn sized_array(&mut self, args: Vec<Value>) -> R<Value> {
        let mut args = args.into_iter();
        let size = args.next().unwrap_or(Value::Null);
        let value = args.next().unwrap_or(Value::Null);
        if size.is_null() {
            return Err(RuntimeError::with_params(
                ErrorCode::ImpossibleCast,
                vec!["null".into(), "integer".into()],
            ));
        }
        let n = longint(&mut self.s.ctx, &size)?;
        let array = Value::Array(Array::new(&self.s.ctx.ram.clone())?);
        stdlib::array::fill(self, &[array.clone(), value, Value::Int(n)])?;
        Ok(array)
    }

    /// `new C(args)` (semantics §6.8).
    fn construct(&mut self, c: ClassIdx, args: Vec<Value>) -> R<Value> {
        self.charge(1)?;
        let def = self.s.classes[c].clone();
        let n_fields = def.field_count();
        let ram = self.s.ctx.ram.clone();
        let inst = Instance::new(&ram, def.clone(), vec![Value::Null; n_fields])?;
        let this = Value::Instance(inst.clone());
        // Field initialisation, root class first.
        let mut chain = self.chain(c);
        chain.reverse();
        let mut index = 0;
        let prog = self.prog;
        for k in chain {
            for fd in &prog.classes[k].fields {
                let v = match &fd.init {
                    Some(e) => {
                        let env = self.s.no_env.clone();
                        let mut frame = self.new_frame(0, env, this.clone(), Some(k));
                        let v = self.eval(e, &mut frame);
                        let v = v.and_then(|v| self.convert(v, &fd.init_conv));
                        self.free_frame(frame);
                        v?
                    }
                    None => {
                        // Oracle: a v5 `big_integer` field's 0 is created (charged) per instance.
                        let big = matches!(fd.conv, Conv::Big(false));
                        if (fd.default.is_null() || big) && self.s.ctx.v(5) {
                            self.type_default(&fd.conv, false)?
                        } else {
                            fd.default.clone()
                        }
                    }
                };
                inst.set(index, v);
                index += 1;
            }
        }
        self.run_constructor(c, &this, args)?;
        Ok(this)
    }

    /// Selects and runs the constructor of `c` for `args` on `this` (arity `n`, `n-1`, … 0).
    fn run_constructor(&mut self, c: ClassIdx, this: &Value, args: Vec<Value>) -> R<()> {
        let n = args.len();
        for k in (0..=n).rev() {
            for dc in self.chain_iter(c) {
                let found = self.prog.classes[dc]
                    .constructors
                    .iter()
                    .find(|m| m.min <= k && k <= m.max)
                    .cloned();
                if let Some(m) = found {
                    // Oracle (TestClass.java:800, v2–5): a null argument for a number or
                    // boolean parameter matches no constructor.
                    if self.prog.funcs[m.func]
                        .params
                        .iter()
                        .zip(&args)
                        .any(|(p, a)| {
                            a.is_null()
                                && matches!(
                                    p.conv,
                                    Conv::Int(false) | Conv::Real(false) | Conv::Bool(false)
                                )
                        })
                    {
                        let name = Value::from(self.prog.classes[c].name.as_str());
                        let count = Value::Int(n as i64);
                        log_error(self, ErrorCode::UnknownConstructor, &[name, count])?;
                        return Ok(());
                    }
                    let mut call_args = args.clone();
                    call_args.truncate(k);
                    match self.ctor_body(dc, &m, this, call_args) {
                        // Oracle (bcc97d9): a Java exception in a constructor is logged, then
                        // the constructors of fewer parameters are tried.
                        Err(e) if e.host_exception => {
                            let params: Vec<Value> =
                                e.params.iter().map(|p| Value::from(p.as_str())).collect();
                            log_error(self, e.code, &params)?;
                            break;
                        }
                        r => return r,
                    }
                }
                if !self.prog.classes[dc].constructors.is_empty() {
                    break;
                }
            }
        }
        // Implicit 0-ary constructor: the parent's 0-ary constructor.
        if let Some(p) = self.prog.classes[c].parent {
            self.run_constructor(p, this, Vec::new())?;
        }
        Ok(())
    }

    fn ctor_body(&mut self, dc: ClassIdx, m: &MethodDef, this: &Value, args: Vec<Value>) -> R<()> {
        let func = &self.prog.funcs[m.func];
        // v5 skips the implicit parent call when the body calls `super(…)`.
        let explicit_super = func
            .body
            .iter()
            .any(|s| matches!(s, Stmt::Expr(Expr::Call(Callee::SuperCtor(_), _), _)));
        if let Some(p) = self.prog.classes[dc].parent
            && !(self.s.ctx.v(5) && explicit_super)
        {
            self.run_constructor(p, this, Vec::new())?;
        }
        self.s.pending_ctor = true;
        self.invoke(
            m.func,
            args,
            this.clone(),
            Some(dc),
            self.s.no_env.clone(),
            true,
        )?;
        Ok(())
    }
}

/// Whether the arguments of a v5 library method called on an untyped receiver match one of
/// its overloads of that arity: an `integer` parameter takes an integer or null only (oracle:
/// `s.charAt(1.5)` and `s.charAt('1')` find no method, TestMethods.java:299). Methods
/// without a known signature always match.
fn dynamic_args_fit(name: &str, args: &[Value]) -> bool {
    let sigs: Vec<_> = leekscript_analysis::signatures::signatures(name)
        .into_iter()
        .filter(|s| s.params.len() == args.len() + 1)
        .collect();
    sigs.is_empty()
        || sigs.iter().any(|s| {
            s.params[1..].iter().zip(args).all(|(t, a)| {
                *t != leekscript_analysis::Type::Int || matches!(a, Value::Int(_) | Value::Null)
            })
        })
}

fn method_sig(name: &str, n: usize) -> String {
    let xs = vec!["x"; n];
    format!("{name}({})", xs.join(", "))
}

/// The foreach iteration loop (semantics §6.3).
fn foreach_steps(
    vm: &mut Vm<'_, '_>,
    key: Option<&Place>,
    value: &Place,
    c: Value,
    body: &[Stmt],
    elem_cost: i64,
    f: &mut Frame,
) -> R<Flow> {
    let mut it = ForIter::new(c);
    while let Some((k, v)) = it.next()? {
        vm.s.ctx.charge(elem_cost)?;
        if let Some(kp) = key {
            vm.write_simple(kp, f, k)?;
        }
        vm.write_simple(value, f, v)?;
        match vm.exec_block(body, f)? {
            Flow::Break => return Ok(Flow::Normal),
            Flow::Return(v) => return Ok(Flow::Return(v)),
            _ => {}
        }
    }
    Ok(Flow::Normal)
}

/// The walk of a `for … in` loop over an iterable value (the value is kept alive until the
/// walk is dropped).
pub(crate) enum ForIter {
    /// Legacy spec §3.7: live walk of the sequence (appended elements are visited).
    Legacy(Rc<LegacyArray>, usize),
    /// Live walk of the array (its length is read at each step).
    Array(Rc<Array>, usize),
    /// Fail-fast map cursor.
    Map(MapCursor),
    /// Fail-fast set cursor and the next key.
    Set(SetCursor, i64),
    /// Integer interval: the next value, the last one, whether it is unbounded, the next key.
    Int(i64, i64, bool, i64),
    /// Real interval: the interval, the next value, the next key.
    Real(Rc<Interval>, f64, i64),
    /// Nothing (left).
    Done,
}

impl ForIter {
    /// Starts walking an iterable value (anything else walks nothing).
    pub(crate) fn new(c: Value) -> ForIter {
        match c {
            Value::Legacy(a) => ForIter::Legacy(a, 0),
            Value::Array(a) => ForIter::Array(a, 0),
            Value::Map(m) => ForIter::Map(MapCursor::new(m)),
            Value::Set(s) => ForIter::Set(SetCursor::new(s), 0),
            Value::Interval(iv) => match iv.bounds {
                Bounds::Int(..) => match (iv.first_int(), iv.last_int()) {
                    (Some(x), Some(last)) => {
                        let unbounded = !iv.is_right_bounded();
                        ForIter::Int(x, last, unbounded, 0)
                    }
                    _ => ForIter::Done,
                },
                Bounds::Real(a, _) => {
                    let x = if iv.left_closed { a } else { a + 1.0 };
                    ForIter::Real(iv, x, 0)
                }
            },
            _ => ForIter::Done,
        }
    }

    /// The next `(key, value)`, `None` at the end.
    pub(crate) fn next(&mut self) -> R<Option<(Value, Value)>> {
        Ok(match self {
            ForIter::Legacy(a, i) => {
                let e = a.entry_at(*i);
                *i += 1;
                e
            }
            ForIter::Array(a, i) => {
                if *i < a.len() {
                    let v = a.get(*i).unwrap_or_default();
                    let k = Value::Int(*i as i64);
                    *i += 1;
                    Some((k, v))
                } else {
                    None
                }
            }
            ForIter::Map(cur) => cur.next_entry()?,
            ForIter::Set(cur, i) => match cur.next_value()? {
                Some(v) => {
                    let k = Value::Int(*i);
                    *i += 1;
                    Some((k, v))
                }
                None => None,
            },
            ForIter::Int(x, last, unbounded, k) => {
                if *unbounded || *x <= *last {
                    let r = (Value::Int(*k), Value::Int(*x));
                    *x = x.wrapping_add(1);
                    *k += 1;
                    Some(r)
                } else {
                    None
                }
            }
            ForIter::Real(iv, x, k) => {
                let Bounds::Real(_, b) = iv.bounds else {
                    return Ok(None);
                };
                let ok = if iv.right_closed { *x <= b } else { *x < b };
                if ok {
                    let r = (Value::Int(*k), Value::Real(*x));
                    *x += 1.0;
                    *k += 1;
                    Some(r)
                } else {
                    None
                }
            }
            ForIter::Done => None,
        })
    }
}

/// Java `==` of two boxed values (`BinOp::BoxedEq`): the same object. Integers in
/// [-128, 127] and booleans are shared boxes (`Long.valueOf`, `Boolean.valueOf`); any other
/// value made by two calls is a distinct object.
fn boxed_identity(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Int(x), Value::Int(y)) => x == y && (-128..=127).contains(x),
        (Value::Bool(x), Value::Bool(y)) => x == y,
        _ => false,
    }
}

impl Host for Vm<'_, '_> {
    fn ctx(&mut self) -> &mut Ctx {
        &mut self.s.ctx
    }

    fn trace(&mut self) -> String {
        self.trace_text()
    }

    fn source_position(&mut self) -> Option<(i64, String)> {
        let &(file, line) = self.s.lines.iter().rev().find(|l| l.1 != 0)?;
        let name = self.prog.files.get(file as usize)?.clone();
        Some((i64::from(line), name))
    }

    fn returned_cell(&mut self) -> bool {
        self.s.ret_cell
    }

    fn param_count(&mut self, f: &Value) -> Option<usize> {
        let Value::Function(func) = f else {
            return None;
        };
        if let FunctionName::System(name) = func.name {
            return stdlib::FUNCTIONS
                .iter()
                .find(|d| d.name == name)
                .map(|d| d.max_args);
        }
        let payload = func.payload.as_ref()?.downcast_ref::<FnPayload>()?;
        let prog = self.prog;
        let methods_max = |c: ClassIdx, name: &str, is_static: bool| {
            self.chain(c).into_iter().find_map(|k| {
                let cl = &prog.classes[k];
                let list = if is_static {
                    &cl.static_methods
                } else {
                    &cl.methods
                };
                list.iter().find(|m| m.name == name).map(|m| m.max)
            })
        };
        match payload {
            FnPayload::Closure { func, .. } => Some(prog.funcs[*func].params.len()),
            FnPayload::Bound { class, name, .. } => methods_max(*class, name, false),
            FnPayload::Unbound { class, name, .. } => {
                methods_max(*class, name, false).map(|n| n + 1)
            }
            FnPayload::Static { class, name, .. } => methods_max(*class, name, true),
            FnPayload::Host(h) => Some(h.max),
        }
    }

    fn call(&mut self, f: &Value, args: &[Value]) -> Result<Value, RuntimeError> {
        self.call_value(f, args.to_vec())
    }

    fn call_element(
        &mut self,
        f: &Value,
        args: &[Value],
        index: usize,
        element: Option<(&Rc<LegacyArray>, &Value)>,
    ) -> Result<Value, RuntimeError> {
        let mut refs = vec![None; index + 1];
        refs[index] = Some(match element {
            Some((a, k)) => CellRef::Elem(a.clone(), k.clone()),
            None => CellRef::Cell(Rc::new(RefCell::new(
                args.get(index).cloned().unwrap_or_default(),
            ))),
        });
        self.s.arg_refs = refs;
        let r = self.call_value(f, args.to_vec());
        self.s.arg_refs.clear();
        r
    }

    fn call_string_method(&mut self, instance: &Value) -> Result<Option<Value>, RuntimeError> {
        let Value::Instance(inst) = instance else {
            return Ok(None);
        };
        let Some(ci) = Self::class_idx(&inst.class) else {
            return Ok(None);
        };
        match self.find_method(ci, "string", 0, false) {
            Some((dc, m)) => {
                self.s.reflective += 1;
                let v = self.invoke(
                    m.func,
                    Vec::new(),
                    instance.clone(),
                    Some(dc),
                    self.s.no_env.clone(),
                    true,
                );
                self.s.reflective -= 1;
                Ok(Some(v?))
            }
            None => Ok(None),
        }
    }
}

/// Cast check of a value read from a typed container (a Java cast: null passes).
fn check_kind(v: &Value, conv: &Conv) -> R<()> {
    let ok = match (conv, v) {
        (_, Value::Null) => true,
        (Conv::Int(_), Value::Int(_))
        | (Conv::Real(_), Value::Real(_))
        | (Conv::Bool(_), Value::Bool(_))
        | (Conv::Str(_), Value::Str(_))
        | (Conv::Big(_), Value::Big(_)) => true,
        (Conv::Int(_) | Conv::Real(_) | Conv::Bool(_) | Conv::Str(_) | Conv::Big(_), _) => false,
        _ => true,
    };
    if ok {
        Ok(())
    } else {
        let to = match conv {
            Conv::Int(_) => "integer",
            Conv::Real(_) => "real",
            Conv::Bool(_) => "boolean",
            Conv::Str(_) => "string",
            _ => "big_integer",
        };
        Err(fatal_cast(v, to))
    }
}

fn conv_nullable(c: &Conv) -> bool {
    match c {
        Conv::None | Conv::Null => true,
        Conv::Int(n)
        | Conv::Real(n)
        | Conv::Bool(n)
        | Conv::Big(n)
        | Conv::Str(n)
        | Conv::Array(n, _)
        | Conv::Map(n, ..)
        | Conv::Set(n, _)
        | Conv::Interval(n)
        | Conv::Object(n)
        | Conv::Function(n)
        | Conv::ClassValue(n)
        | Conv::Instance(n, _)
        | Conv::Union(n, _) => *n,
    }
}

fn conv_name(c: &Conv, classes: &[Class]) -> Option<String> {
    Some(match c {
        Conv::None | Conv::Null => return None,
        Conv::Int(_) => "integer".into(),
        Conv::Real(_) => "real".into(),
        Conv::Bool(_) => "boolean".into(),
        Conv::Big(_) => "big_integer".into(),
        Conv::Str(_) => "string".into(),
        Conv::Array(..) => "Array".into(),
        Conv::Map(..) => "Map".into(),
        Conv::Set(..) => "Set".into(),
        Conv::Interval(_) => "Interval".into(),
        Conv::Object(_) => "Object".into(),
        Conv::Function(_) => "Function".into(),
        Conv::ClassValue(_) => "Class".into(),
        Conv::Instance(_, k) => classes[*k].name.clone(),
        // Oracle: the members in reverse order (`integer | string` → `string | integer`).
        Conv::Union(_, ms) => ms
            .iter()
            .rev()
            .filter_map(|m| conv_name(m, classes))
            .collect::<Vec<_>>()
            .join(" | "),
    })
}

impl HostVm for Vm<'_, '_> {
    fn ctx(&mut self) -> &mut Ctx {
        &mut self.s.ctx
    }

    fn call(
        &mut self,
        host: &mut dyn HostFunctions,
        f: &Value,
        args: &[Value],
    ) -> Result<Value, RuntimeError> {
        let mut inner = Vm {
            prog: self.prog,
            backend: self.backend,
            s: &mut *self.s,
            host: Some(host),
        };
        inner.call_value(f, args.to_vec())
    }

    fn param_count(&mut self, f: &Value) -> Option<usize> {
        Host::param_count(self, f)
    }

    fn take_error_trace(&mut self) -> Option<String> {
        self.s.error_trace.take()
    }

    fn with_runtime(
        &mut self,
        host: &mut dyn HostFunctions,
        f: &mut dyn FnMut(&mut dyn Host) -> Result<Value, RuntimeError>,
    ) -> Result<Value, RuntimeError> {
        let mut inner = Vm {
            prog: self.prog,
            backend: self.backend,
            s: &mut *self.s,
            host: Some(host),
        };
        f(&mut inner)
    }
}
