//! Support for compiling backends: a [`Backend`] runs function bodies in place of the
//! interpreter, through the operations of a [`Body`].
//!
//! A compiled body works on the interpreter's own activation record and state: the
//! interpreter still performs calls (entry charges, argument conversions, call depth and
//! `STACKOVERFLOW`, traces) and only hands the execution of the statements of a body to the
//! backend. The [`Body`] exposes the evaluation steps of the interpreter one node at a time,
//! on *value temporaries* numbered by the backend: every operation takes its operands out of
//! their temporaries and stores its result into a destination temporary ([`NO_TEMP`] drops
//! it), so that values live exactly as long as in the interpreter (RAM accounting follows the
//! drops). Anything the backend does not compile can be handed back whole ([`Body::eval`],
//! [`Body::exec`]).
//!
//! The operation counter can be charged inline through the pointers of
//! [`leekscript_runtime::Ops::raw_parts`]; a compiled body must charge exactly where the
//! interpreter does (operations spec §2, the charges carried by the [`crate::ir`]).

use super::*;

/// The destination "no temporary": the result is dropped at once.
pub const NO_TEMP: u32 = u32::MAX;

/// The inline cache of an instance field read: the instance's class, the reading class and
/// the field's layout index of the last successful read.
pub type MemberCache = std::cell::Cell<Option<(ClassIdx, Option<ClassIdx>, usize)>>;

/// The object operand of a member or element read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operand {
    /// Taken from a temporary.
    Temp(u32),
    /// Read in place from a temporary (left there).
    Borrow(u32),
    /// `this`.
    This,
}

/// [`Body::peek`] tag of `null`.
pub const TAG_NULL: i32 = 0;
/// [`Body::peek`] tag of a boolean (bits 0 or 1).
pub const TAG_BOOL: i32 = 1;
/// [`Body::peek`] tag of an integer (its bits).
pub const TAG_INT: i32 = 2;
/// [`Body::peek`] tag of a real (its IEEE bits).
pub const TAG_REAL: i32 = 3;
/// [`Body::peek`] tag of any other value (bits 0).
pub const TAG_REF: i32 = 4;

/// A compiling backend attached to an [`crate::Ai`].
pub trait Backend {
    /// The layout of the compiled body of function `func` (`None`: it is interpreted).
    fn layout(&self, func: FuncIdx) -> Option<&BodyLayout>;

    /// Whether the body of function `func` is compiled (else it is interpreted).
    fn compiled(&self, func: FuncIdx) -> bool {
        self.layout(func).is_some()
    }

    /// Runs the compiled body of `func` on `body`: its temporaries are reserved
    /// ([`BodyLayout`]) and its parameters bound, in their temporaries or in the frame.
    fn run(&self, func: FuncIdx, body: &mut Body<'_, '_, '_>) -> Result<Exit, RuntimeError>;
}

/// [`BodyLayout`]: a conversion keeps any value.
pub(crate) const ACCEPT_ANY: u8 = 0xFF;
/// [`BodyLayout`]: no tag is known to be kept as it is by a conversion.
pub(crate) const ACCEPT_NONE: u8 = 0xFE;

/// The tag of the values `conv` keeps as they are, without deciding anything else
/// ([`Vm::convert_at`]'s inline cases).
fn accepted_tag(conv: &Conv) -> u8 {
    match conv {
        Conv::None => ACCEPT_ANY,
        Conv::Int(_) => Value::TAG_INT,
        Conv::Real(_) => Value::TAG_REAL,
        Conv::Bool(_) => Value::TAG_BOOL,
        Conv::Str(_) => Value::TAG_STR,
        Conv::Function(_) => Value::TAG_FUNCTION,
        _ => ACCEPT_NONE,
    }
}

/// What the interpreter needs to know to call a compiled body: its value temporaries and
/// `for … in` walks, where it reads its parameters, which of its locals it keeps in
/// temporaries and how much of the frame it uses.
///
/// A call binds the parameters the body reads from temporaries straight into them (the
/// others into the frame), and keeps the values of the body's own locals (*dynamic slots*)
/// in their temporaries until the frame is freed, as the interpreter drops its locals with
/// its frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyLayout {
    temps: u32,
    iters: u32,
    /// Per parameter, the temporary the body reads it from ([`NO_TEMP`]: its frame slot).
    pub(crate) param_temps: Vec<u32>,
    /// Per parameter, the tag of the values its conversion keeps as they are ([`ACCEPT_ANY`]:
    /// any value, [`ACCEPT_NONE`]: to be decided by the conversion).
    pub(crate) param_accept: Vec<u8>,
    /// The same for the conversion of the returned value.
    pub(crate) ret_accept: u8,
    /// The dynamic slots held by the first `keep` temporaries.
    pub(crate) keep: u32,
    /// The other dynamic slots and their temporaries (moved into the frame at the end).
    pub(crate) restore: Vec<(usize, u32)>,
    /// Frame slots the body uses (the first ones).
    frame_slots: usize,
    /// Every parameter is bound into a temporary as it is (no `@` copy, no cell).
    pub(crate) plain: bool,
    /// The call charges its entry (named functions and lambdas).
    pub(crate) entry_charge: bool,
}

impl BodyLayout {
    /// The layout of a compiled body of `func` with `temps` value temporaries and `iters`
    /// walks, reading parameters from temporaries (`params`: frame slot, temporary), keeping
    /// `dyn_slots` (frame slot, temporary) and using the frame slots below `frame_slots` (raised
    /// to cover every parameter left in the frame and every dynamic slot moved back to it).
    pub fn new(
        func: &Func,
        temps: u32,
        iters: u32,
        params: &[(usize, u32)],
        dyn_slots: &[(usize, u32)],
        frame_slots: usize,
    ) -> BodyLayout {
        let mut frame_slots = frame_slots;
        let param_temps: Vec<u32> = func
            .params
            .iter()
            .map(|p| match params.iter().find(|&&(s, _)| s == p.slot) {
                Some(&(_, t)) if !p.boxed && t < temps => t,
                _ => {
                    frame_slots = frame_slots.max(p.slot + 1);
                    NO_TEMP
                }
            })
            .collect();
        let keep = dyn_slots
            .iter()
            .enumerate()
            .take_while(|&(i, &(_, t))| t as usize == i && t < temps)
            .count();
        let restore: Vec<(usize, u32)> = dyn_slots[keep..].to_vec();
        for &(s, _) in &restore {
            frame_slots = frame_slots.max(s + 1);
        }
        let plain = func
            .params
            .iter()
            .zip(&param_temps)
            .all(|(p, &t)| !p.copy && !p.boxed && t != NO_TEMP);
        BodyLayout {
            temps,
            iters,
            plain,
            entry_charge: matches!(func.kind, FuncKind::Named | FuncKind::Lambda),
            param_accept: func.params.iter().map(|p| accepted_tag(&p.conv)).collect(),
            ret_accept: accepted_tag(&func.ret),
            param_temps,
            keep: keep as u32,
            restore,
            frame_slots: frame_slots.min(func.slots.max(1)),
        }
    }

    /// Value temporaries.
    pub fn temps(&self) -> u32 {
        self.temps
    }

    /// `for … in` walks.
    pub fn iters(&self) -> u32 {
        self.iters
    }

    /// Frame slots the body uses.
    pub fn frame_slots(&self) -> usize {
        self.frame_slots
    }
}

/// How a compiled body ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The end of the body was reached (or a `break` / `continue` outside of any loop).
    End,
    /// A `return` (or the main block's final expression): the value was stored with
    /// [`Body::ret`].
    Return,
}

/// How a statement handed to the interpreter ([`Body::exec`]) ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Normally.
    Normal,
    /// With a `break` for the enclosing loop.
    Break,
    /// With a `continue` for the enclosing loop.
    Continue,
    /// With a `return` (the value is stored as by [`Body::ret`]).
    Return,
}

/// One running compiled body: the interpreter, the activation record, the value
/// temporaries, the `for … in` walks in progress and the returned value.
pub struct Body<'a, 'p, 'h> {
    vm: &'a mut Vm<'p, 'h>,
    frame: &'a mut Frame,
    /// Value temporaries (all null between uses; only the first `used` are in use).
    temps: &'a mut Vec<Value>,
    used: usize,
    /// Walks in progress, with the key of the current element when the loop has no key
    /// variable (the interpreter keeps it alive for the whole iteration).
    iters: &'a mut Vec<(ForIter, Value)>,
    ret: Value,
    error: Option<RuntimeError>,
}

/// The offset of the returned value in a [`Body`]: compiled code stores the value of a
/// `return` there in place when none is stored yet.
pub const BODY_RET_OFFSET: usize = std::mem::offset_of!(Body<'static, 'static, 'static>, ret);

impl<'a, 'p, 'h> Body<'a, 'p, 'h> {
    /// A body on `frame` with the buffers `temps` (`used` of them in use, null) and `iters`.
    #[inline(always)]
    pub(crate) fn with(
        vm: &'a mut Vm<'p, 'h>,
        frame: &'a mut Frame,
        temps: &'a mut Vec<Value>,
        iters: &'a mut Vec<(ForIter, Value)>,
        used: usize,
    ) -> Self {
        Body {
            vm,
            frame,
            temps,
            used,
            iters,
            ret: Value::Null,
            error: None,
        }
    }

    /// Drops the temporaries from `keep` on and the walks (in that order); returns the
    /// returned value (the first `keep` temporaries still hold their values).
    #[inline(always)]
    pub(crate) fn finish(self, keep: usize) -> Value {
        let Body {
            temps,
            used,
            iters,
            ret,
            error,
            ..
        } = self;
        let end = used.min(temps.len());
        for t in &mut temps[keep.min(end)..end] {
            if !t.is_null() {
                discard(std::mem::take(t));
            }
        }
        for w in iters.iter_mut() {
            if !matches!(w.0, ForIter::Done) || !w.1.is_null() {
                *w = (ForIter::Done, Value::Null);
            }
        }
        if let Some(e) = error {
            drop(e);
        }
        ret
    }

    // -----------------------------------------------------------------------------------------
    // Bookkeeping

    /// The error of an integer division or remainder by zero for the program's version.
    pub fn division_by_zero(&self) -> RuntimeError {
        RuntimeError::division_by_zero_in(self.vm.s.ctx.v(5))
    }

    /// Records the error that ends the body (taken by [`Body::take_error`]).
    #[inline]
    pub fn set_error(&mut self, e: RuntimeError) {
        self.error = Some(e);
    }

    /// The recorded error (an unknown error if none was recorded).
    pub fn take_error(&mut self) -> RuntimeError {
        self.error.take().unwrap_or_else(|| {
            RuntimeError::with_params(ErrorCode::UnknownError, vec!["jit".to_owned()])
        })
    }

    /// The address of the first value temporary (reserved for the body's [`BodyLayout`], valid until the
    /// body ends: the temporaries are not reallocated meanwhile). Compiled code reads and
    /// writes temporaries in place through it ([`Value`]'s layout is fixed).
    #[inline]
    pub fn temps_ptr(&mut self) -> *mut Value {
        self.temps.as_mut_ptr()
    }

    /// The address of the first global (valid for the run: the globals are never resized).
    #[inline]
    pub fn globals_ptr(&mut self) -> *mut Value {
        self.vm.s.globals.as_mut_ptr()
    }

    /// The address of the first class value, by user class index (valid for the run: the
    /// classes are all built before any code runs).
    #[inline]
    pub fn classes_ptr(&self) -> *const Rc<ClassDef> {
        self.vm.s.classes.as_ptr()
    }

    /// The declaring class and index of static field `name` of class `c` when a read
    /// `C.name` from the running code finds it (it exists and is visible); nothing is
    /// charged or logged.
    pub fn static_slot(&mut self, c: ClassIdx, name: &str) -> Option<(ClassIdx, usize)> {
        let (dc, j) = self.vm.static_field(c, name)?;
        let vis = self.vm.prog.classes[dc].static_fields[j].visibility;
        self.vm
            .visible(dc, vis, self.frame.class)
            .then_some((dc, j))
    }

    /// The address of the statement positions of the running frames (file, line), the last
    /// one being the running body's ([`Body::line`] sets it): valid for the run, its buffer
    /// may move when a call pushes a position.
    #[inline]
    pub fn lines_ptr(&mut self) -> *mut Vec<(u32, u32)> {
        &raw mut self.vm.s.lines
    }

    /// The address of `this` in the activation record (valid until the body ends).
    #[inline]
    pub fn this_ptr(&self) -> *const Value {
        std::ptr::from_ref(&self.frame.this)
    }

    /// The class the running code belongs to (the reading class of member accesses).
    #[inline]
    pub fn class(&self) -> Option<ClassIdx> {
        self.frame.class
    }

    /// The class and layout index of field `name` of the instance in operand `src` as a
    /// member read `o.name` finds it from the running code (visible from its class, when
    /// `visible`), or as an implicit `this.name` does (any field, when not `visible`). The
    /// operand is left in place; nothing is charged or logged.
    pub fn field_slot(
        &mut self,
        src: Operand,
        name: &str,
        visible: bool,
    ) -> Option<(Rc<ClassDef>, usize)> {
        let o: &Value = match src {
            Operand::Temp(t) | Operand::Borrow(t) => self.temps.get(t as usize)?,
            Operand::This => &self.frame.this,
        };
        let Value::Instance(inst) = o else {
            return None;
        };
        let inst = inst.clone();
        let k = if visible {
            let ci = Vm::class_idx(&inst.class)?;
            self.vm.visible_field(ci, &inst, name, self.frame.class)?
        } else {
            inst.class.field_index(name)?
        };
        Some((inst.class.clone(), k))
    }

    /// For a write `o.name = v` (`Place::Member`, the object in temporary `to`) or
    /// `name = v` (`Place::ThisField`): the instance's class, the field's layout index and
    /// the tag of the values its conversion keeps as they are (`0xFF`: any), when
    /// the write is a plain store (a field found, and for `o.name` writable from the running
    /// code: not final, visible). The object is left in place; nothing is charged or logged.
    pub fn field_write_slot(&mut self, p: &Place, to: u32) -> Option<(Rc<ClassDef>, usize, u8)> {
        match p {
            Place::Member(_, name) => {
                let Some(Value::Instance(inst)) = self.temps.get(to as usize) else {
                    return None;
                };
                let inst = inst.clone();
                let ci = Vm::class_idx(&inst.class)?;
                let (c, j, k) = self.vm.field_slot(ci, &inst, name)?;
                let prog = self.vm.prog;
                let fd = &prog.classes[c].fields[j];
                if fd.is_final || !self.vm.visible(c, fd.visibility, self.frame.class) {
                    return None;
                }
                Some((inst.class.clone(), k, accepted_tag(&fd.conv)))
            }
            Place::ThisField(name) => {
                let Value::Instance(inst) = &self.frame.this else {
                    return None;
                };
                let inst = inst.clone();
                let k = self.vm.field_index(&inst, name)?;
                let conv = self.vm.field_conv(&inst, name);
                Some((inst.class.clone(), k, accepted_tag(&conv)))
            }
            _ => None,
        }
    }

    /// The operation counter (for its [`leekscript_runtime::Ops::raw_parts`]).
    #[inline]
    pub fn ops(&self) -> &leekscript_runtime::Ops {
        &self.vm.s.ctx.ops
    }

    /// The position of the running statement as last recorded (file, line).
    pub fn current_line(&self) -> (u32, u32) {
        self.vm.s.lines.last().copied().unwrap_or((0, 0))
    }

    /// Position of the running statement ([`Stmt::Line`]).
    pub fn line(&mut self, file: u32, line: u32) {
        if let Some(top) = self.vm.s.lines.last_mut() {
            *top = (file, line);
        }
    }

    #[inline]
    fn take(&mut self, t: u32) -> Value {
        match self.temps.get_mut(t as usize) {
            Some(v) => std::mem::take(v),
            None => Value::Null,
        }
    }

    #[inline]
    fn put(&mut self, dst: u32, v: Value) {
        if let Some(slot) = self.temps.get_mut(dst as usize) {
            // Temporaries are null when free: only drop when that does not hold.
            discard(std::mem::replace(slot, v));
        } else {
            discard(v);
        }
    }

    /// Moves temporary `src` into `dst`.
    pub fn mov(&mut self, src: u32, dst: u32) {
        let v = self.take(src);
        self.put(dst, v);
    }

    /// The kind of the value in temporary `t` (`TAG_*`) and, for a scalar, its bits.
    pub fn peek(&self, t: u32) -> (i32, i64) {
        match self.temps.get(t as usize) {
            None | Some(Value::Null) => (TAG_NULL, 0),
            Some(Value::Bool(b)) => (TAG_BOOL, i64::from(*b)),
            Some(Value::Int(i)) => (TAG_INT, *i),
            Some(Value::Real(r)) => (TAG_REAL, r.to_bits() as i64),
            Some(_) => (TAG_REF, 0),
        }
    }

    /// Copies temporary `src` into `dst`.
    pub fn clone_temp(&mut self, src: u32, dst: u32) {
        let v = self.temps.get(src as usize).cloned().unwrap_or_default();
        self.put(dst, v);
    }

    /// The value of a typed local declared without initialiser (`conv` its type), into
    /// `dst`.
    pub fn default_value(&mut self, conv: &Conv, dst: u32) -> Result<(), RuntimeError> {
        let v = self.vm.type_default(conv, true)?;
        self.put(dst, v);
        Ok(())
    }

    /// Moves the value of frame slot `slot` (a plain local the backend keeps itself) into
    /// temporary `dst`.
    pub fn load_slot(&mut self, slot: usize, dst: u32) {
        let v = match std::mem::replace(&mut self.frame.slots[slot], Slot::Val(Value::Null)) {
            Slot::Val(v) => v,
            other => other.get(),
        };
        self.put(dst, v);
    }

    /// Moves temporary `t` back into frame slot `slot` (at the end of the body, so that the
    /// value is dropped with the frame as in the interpreter). A scalar or null is left where
    /// it is: dropping it does nothing, and the frame slot of a value the backend keeps is
    /// not used otherwise.
    pub fn restore_slot(&mut self, slot: usize, t: u32) {
        if self
            .temps
            .get(t as usize)
            .is_none_or(|v| v.tag() < Value::TAG_BIG)
        {
            return;
        }
        let v = self.take(t);
        match std::mem::replace(&mut self.frame.slots[slot], Slot::Val(v)) {
            Slot::Val(old) => discard(old),
            other => drop(other),
        }
    }

    /// `x op= v` on an untyped plain local whose value is in temporary `told` (the right
    /// operand in `tv`): the stored value, into `dst`.
    pub fn compound_value(
        &mut self,
        op: AssignOp,
        told: u32,
        tv: u32,
        dst: u32,
    ) -> Result<(), RuntimeError> {
        let old = self.take(told);
        let v = self.take(tv);
        let in_place = if self.vm.s.v1 {
            matches!(old, Value::Legacy(_))
        } else {
            true
        };
        let r = self.vm.compute(op, &old, &v, in_place)?;
        let r = match (op, r) {
            (AssignOp::Div, Value::Int(i)) => Value::Real(i as f64),
            (_, r) => r,
        };
        self.put(dst, r);
        Ok(())
    }

    /// `x++` and the other forms on an untyped plain local whose value is in temporary `t`
    /// (updated in place); the expression's value into `dst`.
    pub fn incdec_temp(
        &mut self,
        t: u32,
        inc: bool,
        prefix: bool,
        dst: u32,
    ) -> Result<(), RuntimeError> {
        let one = Value::Int(1);
        let old = self.temps.get(t as usize).cloned().unwrap_or_default();
        let new = if inc {
            operators::add(self.vm, &old, &one)?
        } else {
            operators::sub(&mut self.vm.s.ctx, &old, &one)?
        };
        self.put(t, new.clone());
        let r = if prefix {
            new
        } else if inc {
            operators::sub(&mut self.vm.s.ctx, &new, &one)?
        } else {
            operators::add(self.vm, &new, &one)?
        };
        self.put(dst, r);
        drop(old);
        Ok(())
    }

    /// Drops temporary `t`.
    pub fn drop_temp(&mut self, t: u32) {
        let v = self.take(t);
        discard(v);
    }

    /// Stores the returned value (taken from temporary `t`).
    pub fn ret(&mut self, t: u32) {
        let v = self.take(t);
        discard(std::mem::replace(&mut self.ret, v));
    }

    // -----------------------------------------------------------------------------------------
    // Scalars

    /// Stores an integer into `dst`.
    pub fn box_int(&mut self, dst: u32, i: i64) {
        self.put(dst, Value::Int(i));
    }

    /// Stores a real into `dst`.
    pub fn box_real(&mut self, dst: u32, r: f64) {
        self.put(dst, Value::Real(r));
    }

    /// Stores a boolean into `dst`.
    pub fn box_bool(&mut self, dst: u32, b: bool) {
        self.put(dst, Value::Bool(b));
    }

    /// The integer in frame slot `slot` (0 if it is not an integer).
    pub fn int_slot(&self, slot: usize) -> i64 {
        match &self.frame.slots[slot] {
            Slot::Val(Value::Int(i)) => *i,
            Slot::Val(_) => 0,
            other => match other.get() {
                Value::Int(i) => i,
                _ => 0,
            },
        }
    }

    /// The real in frame slot `slot` (0 if it is not a real).
    pub fn real_slot(&self, slot: usize) -> f64 {
        match &self.frame.slots[slot] {
            Slot::Val(Value::Real(r)) => *r,
            Slot::Val(_) => 0.0,
            other => match other.get() {
                Value::Real(r) => r,
                _ => 0.0,
            },
        }
    }

    /// The boolean in frame slot `slot`.
    pub fn bool_slot(&self, slot: usize) -> bool {
        match &self.frame.slots[slot] {
            Slot::Val(v) => matches!(v, Value::Bool(true)),
            other => matches!(other.get(), Value::Bool(true)),
        }
    }

    /// Truthiness of temporary `t` (left in place).
    pub fn truthy(&self, t: u32) -> bool {
        self.temps.get(t as usize).is_some_and(truthy)
    }

    // -----------------------------------------------------------------------------------------
    // Whole nodes

    /// Evaluates `e` with the interpreter into `dst`.
    pub fn eval(&mut self, e: &Expr, dst: u32) -> Result<(), RuntimeError> {
        let v = self.vm.eval(e, self.frame)?;
        self.put(dst, v);
        Ok(())
    }

    /// Executes `s` with the interpreter.
    pub fn exec(&mut self, s: &Stmt) -> Result<Step, RuntimeError> {
        Ok(match self.vm.exec(s, self.frame)? {
            Flow::Normal => Step::Normal,
            Flow::Break => Step::Break,
            Flow::Continue => Step::Continue,
            Flow::Return(v) => {
                self.ret = v;
                Step::Return
            }
        })
    }

    /// Reads frame slot `slot` (plain or boxed) into `dst`.
    pub fn local(&mut self, slot: usize, dst: u32) {
        let v = self.frame.slots[slot].get();
        self.put(dst, v);
    }

    /// Reads global `g` into `dst`.
    pub fn global(&mut self, g: usize, dst: u32) {
        let v = self.vm.s.globals[g].clone();
        self.put(dst, v);
    }

    // -----------------------------------------------------------------------------------------
    // Operators and conversions

    /// The step of a node with one operand already evaluated into `t`: unary operators,
    /// conversions (`Cast`, `As`, `CheckElem`, `NonNull`, `Unbox`, `Low64`), `Required`,
    /// `Left` and member reads.
    pub fn post1(&mut self, e: &Expr, t: u32, dst: u32) -> Result<(), RuntimeError> {
        let v = self.take(t);
        let vm = &mut *self.vm;
        let r = match e {
            Expr::Unary(op, _) => match op {
                UnOp::Neg => operators::neg(&mut vm.s.ctx, &v)?,
                UnOp::Not => operators::not(&v),
                UnOp::BitNot => operators::bit_not(&mut vm.s.ctx, &v)?,
            },
            Expr::Required(_) => match v {
                Value::Null => {
                    return Err(RuntimeError::with_params(
                        ErrorCode::UnknownField,
                        vec!["null".into()],
                    ));
                }
                v => v,
            },
            Expr::Member(_, n, optional) => {
                if *optional && v.is_null() {
                    Value::Null
                } else {
                    vm.get_member(&v, n, self.frame.class)?
                }
            }
            Expr::Cast(_, conv) => vm.convert(v, conv)?,
            Expr::Low64(_) => match v {
                Value::Big(b) => Value::Int(convert::big_low64(&b.value)),
                v => v,
            },
            Expr::Unbox(_, conv) => vm.unbox(v, conv)?,
            Expr::As(_, conv) => vm.convert_at(v, conv, CAST_SITE)?,
            Expr::ArgCast(_, conv, site) => vm.convert_at(v, conv, i64::from(*site))?,
            Expr::CheckElem(_, conv) => vm.convert_elem(v, conv)?,
            Expr::NonNull(_, conv) => {
                if v.is_null() && !conv.is_none() {
                    let t = match conv {
                        Conv::Int(_) => "integer",
                        _ => "real",
                    };
                    return Err(RuntimeError::with_params(
                        ErrorCode::ImpossibleCast,
                        vec!["null".into(), t.into()],
                    ));
                }
                v
            }
            _ => v,
        };
        self.put(dst, r);
        Ok(())
    }

    /// Converts temporary `t` with `conv` (typed-slot conversion) into `dst`.
    pub fn convert(&mut self, t: u32, conv: &Conv, dst: u32) -> Result<(), RuntimeError> {
        let v = self.take(t);
        let r = self.vm.convert(v, conv)?;
        self.put(dst, r);
        Ok(())
    }

    /// `a op b` on temporaries `ta` and `tb`, into `dst`.
    pub fn binary(&mut self, op: BinOp, ta: u32, tb: u32, dst: u32) -> Result<(), RuntimeError> {
        let a = self.take(ta);
        let b = self.take(tb);
        let r = self.vm.binary(op, &a, &b)?;
        self.put(dst, r);
        Ok(())
    }

    /// `a op b` for an operator yielding a boolean (comparisons, equalities, `xor`, `in`,
    /// `instanceof`).
    pub fn binary_bool(&mut self, op: BinOp, ta: u32, tb: u32) -> Result<bool, RuntimeError> {
        let a = self.take(ta);
        let b = self.take(tb);
        Ok(matches!(self.vm.binary(op, &a, &b)?, Value::Bool(true)))
    }

    fn operand_value(&mut self, src: Operand) -> Option<Value> {
        match src {
            Operand::Temp(t) => Some(self.take(t)),
            _ => None,
        }
    }

    /// `o.name` (an [`Expr::Member`] node) on operand `src`, into `dst`, with the inline
    /// cache `cache` of the node for instance fields.
    pub fn member(
        &mut self,
        e: &Expr,
        src: Operand,
        dst: u32,
        cache: &MemberCache,
    ) -> Result<(), RuntimeError> {
        let Expr::Member(_, name, optional) = e else {
            return Ok(());
        };
        let owned = self.operand_value(src);
        let o: &Value = match (src, &owned) {
            (_, Some(v)) => v,
            (Operand::Borrow(t), _) => self.temps.get(t as usize).unwrap_or(&Value::Null),
            _ => &self.frame.this,
        };
        let from = self.frame.class;
        let v = if let Value::Instance(inst) = o
            && let Some(ci) = Vm::class_idx(&inst.class)
        {
            match cache.get() {
                Some((c, f, k)) if c == ci && f == from => inst.get(k).unwrap_or_default(),
                _ => match self.vm.visible_field(ci, inst, name, from) {
                    Some(k) => {
                        cache.set(Some((ci, from, k)));
                        inst.get(k).unwrap_or_default()
                    }
                    None => self.vm.get_member(o, name, from)?,
                },
            }
        } else if *optional && o.is_null() {
            Value::Null
        } else {
            self.vm.get_member(o, name, from)?
        };
        if let Some(o) = owned {
            discard(o);
        }
        self.put(dst, v);
        Ok(())
    }

    /// `o[k]` (an [`Expr::Index`] node) on operand `src` and the key in temporary `tk` (or
    /// the integer `int_key`), into `dst`.
    pub fn index_of(
        &mut self,
        e: &Expr,
        src: Operand,
        tk: u32,
        int_key: Option<i64>,
        dst: u32,
    ) -> Result<(), RuntimeError> {
        let owned = self.operand_value(src);
        let k = match int_key {
            Some(i) => Value::Int(i),
            None => self.take(tk),
        };
        let o: &Value = match (src, &owned) {
            (_, Some(v)) => v,
            (Operand::Borrow(t), _) => self.temps.get(t as usize).unwrap_or(&Value::Null),
            _ => &self.frame.this,
        };
        let v = self.vm.index_get(o, &k, self.frame.class)?;
        let v = match e {
            Expr::Index(_, _, _, check) if !check.is_none() => self.vm.read_cast(v, check)?,
            _ => v,
        };
        if let Some(o) = owned {
            discard(o);
        }
        discard(k);
        self.put(dst, v);
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // Literals

    /// An array literal (a legacy one when `legacy`) of the `n` temporaries from `t0`.
    pub fn array(&mut self, t0: u32, n: u32, legacy: bool, dst: u32) -> Result<(), RuntimeError> {
        let vs: Vec<Value> = (t0..t0 + n).map(|t| self.take(t)).collect();
        let v = if legacy {
            Value::Legacy(legacy::literal(&mut self.vm.s.ctx, vs)?)
        } else {
            let ram = self.vm.s.ctx.ram.clone();
            Value::Array(Array::from_vec(&ram, vs)?)
        };
        self.put(dst, v);
        Ok(())
    }

    /// A legacy key/value literal of the `n` (key, value) temporary pairs from `t0`.
    pub fn legacy_map(&mut self, t0: u32, n: u32, dst: u32) -> Result<(), RuntimeError> {
        let mut vs = Vec::with_capacity(n as usize);
        for i in 0..n {
            let k = self.take(t0 + 2 * i);
            let v = self.take(t0 + 2 * i + 1);
            vs.push((k, v));
        }
        let v = Value::Legacy(legacy::literal_entries(&mut self.vm.s.ctx, vs)?);
        self.put(dst, v);
        Ok(())
    }

    /// An empty map (a map literal before its entries) into `dst`.
    pub fn map_new(&mut self, dst: u32) -> Result<(), RuntimeError> {
        let ram = self.vm.s.ctx.ram.clone();
        let m = Map::new(&ram)?;
        self.put(dst, Value::Map(m));
        Ok(())
    }

    /// Inserts an entry of a map literal.
    pub fn map_insert(&mut self, tm: u32, tk: u32, tv: u32) -> Result<(), RuntimeError> {
        let k = self.take(tk);
        let v = self.take(tv);
        if let Some(Value::Map(m)) = self.temps.get(tm as usize) {
            m.insert(k, v)?;
        }
        Ok(())
    }

    /// An empty object (an object literal before its fields) into `dst`.
    pub fn object_new(&mut self, dst: u32) -> Result<(), RuntimeError> {
        let ram = self.vm.s.ctx.ram.clone();
        let o = Object::new(&ram)?;
        self.put(dst, Value::Object(o));
        Ok(())
    }

    /// Sets field `name` of an object literal (its charge is the backend's).
    pub fn object_set(&mut self, to: u32, name: &str, tv: u32) -> Result<(), RuntimeError> {
        let v = self.take(tv);
        if let Some(Value::Object(o)) = self.temps.get(to as usize) {
            o.set(LStr::from(name), v)?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // Calls

    /// A call once its parts are evaluated (versions 2+): `pre` holds the called value, the
    /// receiver (not null for `?.`) or the object, `pre2` the key of `o[k](…)` ([`NO_TEMP`]
    /// when unused); the `n` arguments are in the temporaries from `t0`.
    pub fn call(
        &mut self,
        callee: &Callee,
        pre: u32,
        pre2: u32,
        t0: u32,
        n: u32,
        dst: u32,
    ) -> Result<(), RuntimeError> {
        // Calls by name take their arguments in place (no argument buffer): library and host
        // functions read them, user functions and methods of `this` move them into their
        // frame; what is left is dropped after the call, last first, as the interpreter drops
        // its buffer.
        let range = t0 as usize..(t0 + n) as usize;
        let r = match callee {
            Callee::System(def) | Callee::Namespace(def) if range.end <= self.temps.len() => {
                return self.call_system(def, t0, n, dst);
            }
            Callee::Host(id) if range.end <= self.temps.len() => {
                return self.call_host(*id, t0, n, dst);
            }
            Callee::Method(..) => {
                return self.call_method_at(callee, pre, pre2, t0, n, dst, None);
            }
            Callee::ThisMethod(c, name) if range.end <= self.temps.len() => {
                let site = MemberCache::new(None);
                return self.call_this_method(*c, name, t0, n, dst, &site);
            }
            Callee::User(func) if range.end <= self.temps.len() => {
                return self.call_user(*func, t0, n, dst);
            }
            Callee::Static(c, name)
                if range.end <= self.temps.len()
                    && let Some((func, dc)) =
                        self.vm
                            .static_method(*c, name, n as usize, self.frame.class) =>
            {
                let env = self.vm.s.no_env.clone();
                let r = self.vm.invoke_from(
                    func,
                    &mut self.temps[range.clone()],
                    Value::Null,
                    Some(dc),
                    env,
                    true,
                );
                // A call that returns moved or dropped every argument.
                if r.is_err() {
                    self.drop_args(range);
                }
                r
            }
            _ => {
                let a = self.take(pre);
                let b = self.take(pre2);
                let mut args = self.vm.arg_buffer(n as usize);
                for t in t0..t0 + n {
                    let v = self.take(t);
                    args.push(v);
                }
                self.vm.call_dispatch(callee, a, b, args, self.frame)
            }
        };
        let v = r?;
        self.put(dst, v);
        Ok(())
    }

    /// `f(…)` of library function `def` (by name or namespace), the `n` arguments in the
    /// temporaries from `t0` (read in place, dropped after the call, last first).
    pub fn call_system(
        &mut self,
        def: &FnDef,
        t0: u32,
        n: u32,
        dst: u32,
    ) -> Result<(), RuntimeError> {
        let range = t0 as usize..(t0 + n) as usize;
        let r = match self.temps.get(range.clone()) {
            Some(args) => self.vm.call_system(def, args),
            None => Ok(Value::Null),
        };
        self.drop_args(range);
        self.put(dst, r?);
        Ok(())
    }

    /// `f(…)` of host function `id`, as [`Body::call_system`].
    pub fn call_host(&mut self, id: FnId, t0: u32, n: u32, dst: u32) -> Result<(), RuntimeError> {
        let range = t0 as usize..(t0 + n) as usize;
        let r = match self.temps.get(range.clone()) {
            Some(args) => self.vm.call_host(id, args),
            None => Ok(Value::Null),
        };
        self.drop_args(range);
        self.put(dst, r?);
        Ok(())
    }

    /// `f(…)` of user function `func` by name: the arguments are moved from the temporaries
    /// from `t0` into the callee, what is left is dropped after the call, last first.
    pub fn call_user(
        &mut self,
        func: FuncIdx,
        t0: u32,
        n: u32,
        dst: u32,
    ) -> Result<(), RuntimeError> {
        let range = t0 as usize..(t0 + n) as usize;
        let Some(args) = self.temps.get_mut(range.clone()) else {
            self.put(dst, Value::Null);
            return Ok(());
        };
        let env = self.vm.s.no_env.clone();
        let r = self
            .vm
            .invoke_from(func, args, Value::Null, None, env, true);
        // A call that returns moved or dropped every argument.
        match r {
            Ok(v) => {
                self.put(dst, v);
                Ok(())
            }
            Err(e) => {
                self.drop_args(range);
                Err(e)
            }
        }
    }

    /// `m(…)` inside class `c` (method of `this` or static method), as [`Body::call_user`].
    /// `site` is the call site's cache (the class of `this` and the method found).
    pub fn call_this_method(
        &mut self,
        c: ClassIdx,
        name: &str,
        t0: u32,
        n: u32,
        dst: u32,
        site: &MemberCache,
    ) -> Result<(), RuntimeError> {
        let range = t0 as usize..(t0 + n) as usize;
        let target = self
            .vm
            .this_method_at(site, &self.frame.this, c, name, n as usize);
        let r = match (target, range.end <= self.temps.len()) {
            (Some((func, this, dc)), true) => {
                let env = self.vm.s.no_env.clone();
                let r = self.vm.invoke_from(
                    func,
                    &mut self.temps[range.clone()],
                    this,
                    Some(dc),
                    env,
                    true,
                );
                // A call that returns moved or dropped every argument.
                if let Ok(v) = r {
                    self.put(dst, v);
                    return Ok(());
                }
                r
            }
            _ => Ok(Value::Null),
        };
        self.drop_args(range);
        self.put(dst, r?);
        Ok(())
    }

    /// `o.m(…)` (`callee` a [`Callee::Method`]), the receiver in temporary `pre`, the `n`
    /// arguments in the temporaries from `t0`, with the call site's cache `site` (the
    /// receiver's class and the method found).
    pub fn call_method(
        &mut self,
        callee: &Callee,
        pre: u32,
        t0: u32,
        n: u32,
        dst: u32,
        site: &MemberCache,
    ) -> Result<(), RuntimeError> {
        self.call_method_at(callee, pre, NO_TEMP, t0, n, dst, Some(site))
    }

    /// [`Body::call`] of a [`Callee::Method`].
    #[allow(clippy::too_many_arguments)]
    fn call_method_at(
        &mut self,
        callee: &Callee,
        pre: u32,
        pre2: u32,
        t0: u32,
        n: u32,
        dst: u32,
        site: Option<&MemberCache>,
    ) -> Result<(), RuntimeError> {
        let range = t0 as usize..(t0 + n) as usize;
        let r = match callee {
            Callee::Method(_, name, resolved, _, dynamic)
                if range.end <= self.temps.len()
                    && matches!(self.temps.get(pre as usize), Some(Value::Instance(_))) =>
            {
                let o = self.take(pre);
                let from = self.frame.class;
                let found = self.vm.instance_method_from(
                    &o,
                    name,
                    *resolved,
                    *dynamic,
                    &mut self.temps[range.clone()],
                    from,
                    site,
                );
                match found {
                    Some(r) => {
                        self.drop_args(range);
                        discard(o);
                        discard(self.take(pre2));
                        r
                    }
                    None => {
                        let b = self.take(pre2);
                        let mut args = self.vm.arg_buffer(n as usize);
                        for t in t0..t0 + n {
                            let v = self.take(t);
                            args.push(v);
                        }
                        self.vm.call_dispatch(callee, o, b, args, self.frame)
                    }
                }
            }
            _ => {
                let a = self.take(pre);
                let b = self.take(pre2);
                let mut args = self.vm.arg_buffer(n as usize);
                for t in t0..t0 + n {
                    let v = self.take(t);
                    args.push(v);
                }
                self.vm.call_dispatch(callee, a, b, args, self.frame)
            }
        };
        let v = r?;
        self.put(dst, v);
        Ok(())
    }

    /// Drops the arguments left in the temporaries `range` after a call, last first.
    #[inline]
    fn drop_args(&mut self, range: std::ops::Range<usize>) {
        let Some(args) = self.temps.get_mut(range) else {
            return;
        };
        for v in args.iter_mut().rev() {
            if !v.is_null() {
                discard(std::mem::take(v));
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Places

    /// Stores temporary `t` into a variable, global, `this` field or static field place;
    /// the stored value goes to `dst`.
    pub fn write(&mut self, p: &Place, t: u32, dst: u32) -> Result<(), RuntimeError> {
        let v = self.take(t);
        let r = self.vm.write_simple(p, self.frame, v)?;
        self.put(dst, r);
        Ok(())
    }

    fn place_key(&mut self, p: &Place, tk: u32) -> Value {
        match p {
            // The name is read from the place itself.
            Place::Member(..) => Value::Null,
            _ => self.take(tk),
        }
    }

    /// `o[k] = v` / `o.name = v` (the key temporary is unused for a member).
    pub fn write_obj(
        &mut self,
        p: &Place,
        to: u32,
        tk: u32,
        tv: u32,
        dst: u32,
    ) -> Result<(), RuntimeError> {
        let o = self.take(to);
        let k = self.place_key(p, tk);
        let v = self.take(tv);
        let r = self.vm.write_obj(p, &o, &k, v, self.frame.class)?;
        self.put(dst, r);
        Ok(())
    }

    /// The current value of the target of a compound assignment (variable, global, field,
    /// static field), into `dst`.
    pub fn compound_old(&mut self, op: AssignOp, p: &Place, dst: u32) -> Result<(), RuntimeError> {
        let v = self.vm.compound_old(op, p, self.frame)?;
        self.put(dst, v);
        Ok(())
    }

    /// Completes a compound assignment begun by [`Body::compound_old`].
    pub fn compound_finish(
        &mut self,
        op: AssignOp,
        p: &Place,
        told: u32,
        tv: u32,
        dst: u32,
    ) -> Result<(), RuntimeError> {
        let old = self.take(told);
        let v = self.take(tv);
        let r = self.vm.compound_finish(op, p, old, v, self.frame)?;
        self.put(dst, r);
        Ok(())
    }

    /// `o[k] op= v` / `o.name op= v`.
    pub fn compound_obj(
        &mut self,
        op: AssignOp,
        p: &Place,
        to: u32,
        tk: u32,
        tv: u32,
        dst: u32,
    ) -> Result<(), RuntimeError> {
        let o = self.take(to);
        let k = self.place_key(p, tk);
        let v = self.take(tv);
        let r = self.vm.compound_obj(op, p, o, k, v, self.frame)?;
        self.put(dst, r);
        Ok(())
    }

    /// `o[k]++` and the other forms (an [`Expr::IncDec`] on an element or member).
    pub fn incdec_obj(&mut self, e: &Expr, to: u32, tk: u32, dst: u32) -> Result<(), RuntimeError> {
        let Expr::IncDec { place, inc, prefix } = e else {
            return Ok(());
        };
        let o = self.take(to);
        let k = self.place_key(place, tk);
        let r = self.vm.incdec_obj(place, o, k, *inc, *prefix, self.frame)?;
        self.put(dst, r);
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // Statements

    /// Completes the declaration `s` of a plain (not captured) local: converts the
    /// initialiser's value in temporary `t` (or makes the default value) and stores it.
    pub fn decl(&mut self, s: &Stmt, t: u32) -> Result<(), RuntimeError> {
        let Stmt::Decl {
            slot, init, conv, ..
        } = s
        else {
            return Ok(());
        };
        let v = match init {
            Some(_) => {
                let v = self.take(t);
                self.vm.convert(v, conv)?
            }
            None => self.vm.type_default(conv, true)?,
        };
        self.frame.slots[*slot] = Slot::Val(v);
        Ok(())
    }

    /// Whether `global g = …` (global `index`) runs now: true the first time only.
    pub fn global_begin(&mut self, index: usize) -> bool {
        if self.vm.s.globals_init[index] {
            return false;
        }
        self.vm.s.globals_init[index] = true;
        true
    }

    /// Completes `global g = …` (statement `s`) with the initialiser's value in `t`.
    pub fn global_set(&mut self, s: &Stmt, t: u32) -> Result<(), RuntimeError> {
        let Stmt::Global {
            index, init, conv, ..
        } = s
        else {
            return Ok(());
        };
        let v = match init {
            Some(_) => {
                let v = self.take(t);
                self.vm.convert(v, conv)?
            }
            None => self.vm.type_default(conv, true)?,
        };
        self.vm.s.globals[*index] = v;
        Ok(())
    }

    /// Starts the `for … in` statement `s` on the iterated value in temporary `t`, as walk
    /// `it`: false when there is nothing to walk (a non-iterable value is logged, or skipped
    /// in v1). Creates the cells of captured loop variables and charges the declarations.
    pub fn iter_start(&mut self, s: &Stmt, t: u32, it: u32) -> Result<bool, RuntimeError> {
        let Stmt::ForIn {
            decl_cost,
            fresh_boxes,
            ..
        } = s
        else {
            return Ok(false);
        };
        let c = self.take(t);
        let iterable_ok = matches!(
            c,
            Value::Array(_) | Value::Map(_) | Value::Set(_) | Value::Interval(_) | Value::Legacy(_)
        );
        if !iterable_ok && self.vm.s.v1 {
            return Ok(false);
        }
        if !iterable_ok {
            log_error(self.vm, ErrorCode::NotIterable, std::slice::from_ref(&c))?;
            return Ok(false);
        }
        for &slot in fresh_boxes {
            self.frame.slots[slot] = Slot::Cell(Rc::new(RefCell::new(Value::Null)));
        }
        self.vm.s.ctx.charge(*decl_cost)?;
        self.iters[it as usize] = (ForIter::new(c), Value::Null);
        Ok(true)
    }

    /// The next element of walk `it`: its key into `tk`, its value into `tv`; false at the
    /// end. The key is dropped by the next step when `tk` is [`NO_TEMP`] (as the
    /// interpreter keeps it for the whole iteration).
    pub fn iter_next(&mut self, it: u32, tk: u32, tv: u32) -> Result<bool, RuntimeError> {
        let walk = &mut self.iters[it as usize];
        walk.1 = Value::Null;
        match walk.0.next()? {
            Some((k, v)) => {
                if tk == NO_TEMP {
                    walk.1 = k;
                } else {
                    self.put(tk, k);
                }
                self.put(tv, v);
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Ends walk `it` (drops the iterated value).
    pub fn iter_end(&mut self, it: u32) {
        let walk = &mut self.iters[it as usize];
        walk.1 = Value::Null;
        walk.0 = ForIter::Done;
    }
}
