//! The serialised form of a lowered program ([`leekscript_vm::ir::Program`]), embedded in a
//! plugin: the interpreter still runs the calls, the constructs the code generator hands to
//! it and the helpers' operations on the program's nodes.
//!
//! A compact little-endian binary encoding (LEB128 integers), written and read by hand so
//! that it can keep what the interpreter observes:
//!
//! * **sharing**: string constants, big-integer constants and host-function values that are
//!   one object in the program are one object again after decoding (the string literals of
//!   a program are interned: string identity decides some equality charges);
//! * **library references** (`&'static FnDef`, library function names) are stored as their
//!   index in the library registry of this toolchain build (the toolchain version is checked
//!   before decoding).
//!
//! Decoding never panics on malformed input: every read is bounds-checked and errors are
//! returned (the payload is also checksummed by the plugin header).

use std::collections::HashMap;
use std::rc::Rc;

use leekscript_host::FnId;
use leekscript_runtime::stdlib::{FUNCTIONS, FnDef};
use leekscript_runtime::value::{BigValue, BuiltinClass};
use leekscript_runtime::{LStr, Ram, Value, Visibility};
use leekscript_vm::ir::{
    AssignOp, BinOp, Callee, CapSrc, Class, Conv, Expr, FieldDef, Func, FuncKind, HostFn,
    IntervalKind, MethodDef, NumKind, OverloadCase, Param, Place, Program, SetElem, Stmt,
    SwitchClause, SwitchShape, UnOp,
};

/// A program or payload that cannot be encoded or decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecError(pub String);

impl std::fmt::Display for CodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CodecError {}

type R<T> = Result<T, CodecError>;

fn bad<T>(what: &str) -> R<T> {
    Err(CodecError(format!("malformed payload: {what}")))
}

const UN_OPS: [UnOp; 3] = [UnOp::Neg, UnOp::Not, UnOp::BitNot];

const BIN_OPS: [BinOp; 28] = [
    BinOp::Add,
    BinOp::Sub,
    BinOp::Mul,
    BinOp::Div,
    BinOp::IntDiv,
    BinOp::Mod,
    BinOp::Pow,
    BinOp::BitAnd,
    BinOp::BitOr,
    BinOp::BitXor,
    BinOp::Shl,
    BinOp::Shr,
    BinOp::UShr,
    BinOp::Lt,
    BinOp::Le,
    BinOp::Gt,
    BinOp::Ge,
    BinOp::Eq,
    BinOp::Ne,
    BinOp::LooseEq,
    BinOp::LooseNe,
    BinOp::DivV1,
    BinOp::ModV1,
    BinOp::Xor,
    BinOp::In,
    BinOp::NotIn,
    BinOp::Instanceof,
    BinOp::BoxedEq,
];

const ASSIGN_OPS: [AssignOp; 15] = [
    AssignOp::Add,
    AssignOp::Sub,
    AssignOp::Mul,
    AssignOp::Div,
    AssignOp::IntDiv,
    AssignOp::Mod,
    AssignOp::Pow,
    AssignOp::Shl,
    AssignOp::Shr,
    AssignOp::UShr,
    AssignOp::BitAnd,
    AssignOp::BitOr,
    AssignOp::BitXor,
    AssignOp::DivV1,
    AssignOp::ModV1,
];

const INTERVAL_KINDS: [IntervalKind; 3] =
    [IntervalKind::Int, IntervalKind::Real, IntervalKind::Dynamic];

const FUNC_KINDS: [FuncKind; 4] = [
    FuncKind::Main,
    FuncKind::Named,
    FuncKind::Lambda,
    FuncKind::Method,
];

const VISIBILITIES: [Visibility; 3] = [
    Visibility::Public,
    Visibility::Protected,
    Visibility::Private,
];

/// The type names of [`Expr::TypedTarget`].
const TYPED_TARGETS: [&str; 2] = ["Array", "Map"];

fn index_of<T: PartialEq>(all: &[T], x: &T, what: &str) -> R<u8> {
    match all.iter().position(|y| y == x) {
        Some(i) => Ok(i as u8),
        None => Err(CodecError(format!("cannot encode {what}"))),
    }
}

// ---------------------------------------------------------------------------------------------
// Writer

/// Encodes values into bytes.
#[derive(Default)]
pub(crate) struct Writer {
    pub(crate) buf: Vec<u8>,
    strings: HashMap<(*const u16, usize), u32>,
    bigs: HashMap<*const BigValue, u32>,
    hosts: HashMap<*const HostFn, u32>,
}

impl Writer {
    pub(crate) fn u8(&mut self, x: u8) {
        self.buf.push(x);
    }

    pub(crate) fn bool(&mut self, x: bool) {
        self.u8(u8::from(x));
    }

    pub(crate) fn uv(&mut self, mut x: u64) {
        loop {
            let b = (x & 0x7f) as u8;
            x >>= 7;
            if x == 0 {
                self.buf.push(b);
                return;
            }
            self.buf.push(b | 0x80);
        }
    }

    pub(crate) fn us(&mut self, x: usize) {
        self.uv(x as u64);
    }

    pub(crate) fn u32(&mut self, x: u32) {
        self.uv(u64::from(x));
    }

    pub(crate) fn iv(&mut self, x: i64) {
        // Zigzag.
        self.uv(((x << 1) ^ (x >> 63)) as u64);
    }

    pub(crate) fn bytes(&mut self, b: &[u8]) {
        self.us(b.len());
        self.buf.extend_from_slice(b);
    }

    pub(crate) fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }

    fn strings(&mut self, ss: &[String]) {
        self.us(ss.len());
        for s in ss {
            self.str(s);
        }
    }

    fn opt_us(&mut self, x: Option<usize>) {
        match x {
            None => self.u8(0),
            Some(x) => {
                self.u8(1);
                self.us(x);
            }
        }
    }

    /// A shared object: writes the index + 1 of the same object written earlier, else `0`
    /// and returns `true` (the object follows).
    fn first<K: std::hash::Hash + Eq>(
        &mut self,
        which: fn(&mut Self) -> &mut HashMap<K, u32>,
        key: K,
    ) -> bool {
        let map = which(self);
        let next = map.len() as u32;
        match map.get(&key).copied() {
            Some(i) => {
                self.uv(u64::from(i) + 1);
                false
            }
            None => {
                map.insert(key, next);
                self.uv(0);
                true
            }
        }
    }

    fn lstr(&mut self, s: &LStr) {
        // The units of one string object live in its own allocation.
        let key = (s.units().as_ptr(), s.units().len());
        if self.first(|w| &mut w.strings, key) {
            let units = s.units();
            self.us(units.len());
            for &u in units {
                self.uv(u64::from(u));
            }
        }
    }

    fn value(&mut self, v: &Value) -> R<()> {
        match v {
            Value::Null => self.u8(0),
            Value::Bool(b) => {
                self.u8(1);
                self.bool(*b);
            }
            Value::Int(i) => {
                self.u8(2);
                self.iv(*i);
            }
            Value::Real(r) => {
                self.u8(3);
                self.buf.extend_from_slice(&r.to_bits().to_le_bytes());
            }
            Value::Big(b) => {
                self.u8(4);
                if self.first(|w| &mut w.bigs, Rc::as_ptr(b)) {
                    self.bytes(&b.value.to_signed_bytes_le());
                }
            }
            Value::Str(s) => {
                self.u8(5);
                self.lstr(s);
            }
            other => return Err(CodecError(format!("cannot encode the constant {other:?}"))),
        }
        Ok(())
    }

    fn fn_def(&mut self, d: &'static FnDef) -> R<()> {
        match FUNCTIONS.iter().position(|f| std::ptr::eq(f, d)) {
            Some(i) => {
                self.us(i);
                Ok(())
            }
            None => Err(CodecError(format!(
                "library function {} is not registered",
                d.name
            ))),
        }
    }

    fn builtin(&mut self, b: BuiltinClass) -> R<()> {
        let i = index_of(&BuiltinClass::ALL, &b, "a built-in class")?;
        self.u8(i);
        Ok(())
    }

    pub(crate) fn program(&mut self, p: &Program) -> R<()> {
        self.us(p.funcs.len());
        for f in &p.funcs {
            self.func(f)?;
        }
        self.us(p.classes.len());
        for c in &p.classes {
            self.class(c)?;
        }
        self.us(p.globals);
        self.us(p.global_defaults.len());
        for v in &p.global_defaults {
            self.value(v)?;
        }
        self.strings(&p.files);
        Ok(())
    }

    fn func(&mut self, f: &Func) -> R<()> {
        self.str(&f.name);
        self.u8(index_of(&FUNC_KINDS, &f.kind, "a function kind")?);
        self.us(f.params.len());
        for p in &f.params {
            self.us(p.slot);
            self.bool(p.boxed);
            self.conv(&p.conv)?;
            match &p.default {
                None => self.u8(0),
                Some((e, c)) => {
                    self.u8(1);
                    self.expr(e)?;
                    self.iv(*c);
                }
            }
            self.bool(p.copy);
            self.bool(p.by_ref);
        }
        self.us(f.slots);
        self.stmts(&f.body)?;
        self.conv(&f.ret)?;
        self.value(&f.ret_default)
    }

    fn class(&mut self, c: &Class) -> R<()> {
        self.str(&c.name);
        self.opt_us(c.parent);
        for fs in [&c.fields, &c.static_fields] {
            self.us(fs.len());
            for f in fs {
                self.field(f)?;
            }
        }
        for ms in [&c.methods, &c.static_methods, &c.constructors] {
            self.us(ms.len());
            for m in ms {
                self.str(&m.name);
                self.us(m.min);
                self.us(m.max);
                self.us(m.func);
                self.u8(index_of(&VISIBILITIES, &m.visibility, "a visibility")?);
            }
        }
        Ok(())
    }

    fn field(&mut self, f: &FieldDef) -> R<()> {
        self.str(&f.name);
        self.conv(&f.conv)?;
        self.conv(&f.content_conv)?;
        self.conv(&f.init_conv)?;
        self.opt_expr(f.init.as_ref())?;
        self.value(&f.default)?;
        self.u8(index_of(&VISIBILITIES, &f.visibility, "a visibility")?);
        self.bool(f.is_final);
        match &f.constant {
            None => self.u8(0),
            Some(v) => {
                self.u8(1);
                self.value(v)?;
            }
        }
        Ok(())
    }

    fn conv(&mut self, c: &Conv) -> R<()> {
        match c {
            Conv::None => self.u8(0),
            Conv::Int(n) => self.tag_bool(1, *n),
            Conv::Real(n) => self.tag_bool(2, *n),
            Conv::Bool(n) => self.tag_bool(3, *n),
            Conv::Big(n) => self.tag_bool(4, *n),
            Conv::Str(n) => self.tag_bool(5, *n),
            Conv::Array(n, e) => {
                self.tag_bool(6, *n);
                self.conv(e)?;
            }
            Conv::Map(n, k, v) => {
                self.tag_bool(7, *n);
                self.conv(k)?;
                self.conv(v)?;
            }
            Conv::Set(n, e) => {
                self.tag_bool(8, *n);
                self.conv(e)?;
            }
            Conv::Interval(n) => self.tag_bool(9, *n),
            Conv::Object(n) => self.tag_bool(10, *n),
            Conv::Function(n) => self.tag_bool(11, *n),
            Conv::ClassValue(n) => self.tag_bool(12, *n),
            Conv::Instance(n, c) => {
                self.tag_bool(13, *n);
                self.us(*c);
            }
            Conv::Union(n, ms) => {
                self.tag_bool(14, *n);
                self.us(ms.len());
                for m in ms {
                    self.conv(m)?;
                }
            }
            Conv::Null => self.u8(15),
        }
        Ok(())
    }

    fn tag_bool(&mut self, tag: u8, b: bool) {
        self.u8(tag);
        self.bool(b);
    }

    fn stmts(&mut self, ss: &[Stmt]) -> R<()> {
        self.us(ss.len());
        for s in ss {
            self.stmt(s)?;
        }
        Ok(())
    }

    fn opt_expr(&mut self, e: Option<&Expr>) -> R<()> {
        match e {
            None => self.u8(0),
            Some(e) => {
                self.u8(1);
                self.expr(e)?;
            }
        }
        Ok(())
    }

    fn opt_box(&mut self, e: &Option<Box<Expr>>) -> R<()> {
        self.opt_expr(e.as_deref())
    }

    fn stmt(&mut self, s: &Stmt) -> R<()> {
        stacker::maybe_grow(64 * 1024, 1024 * 1024, || self.stmt_inner(s))
    }

    fn stmt_inner(&mut self, s: &Stmt) -> R<()> {
        match s {
            Stmt::Line(f, l) => {
                self.u8(0);
                self.u32(*f);
                self.u32(*l);
            }
            Stmt::Expr(e, c) => {
                self.u8(1);
                self.expr(e)?;
                self.iv(*c);
            }
            Stmt::Result(e, c) => {
                self.u8(2);
                self.expr(e)?;
                self.iv(*c);
            }
            Stmt::Decl {
                slot,
                boxed,
                init,
                conv,
                default,
                cost,
                box_charge,
            } => {
                self.u8(3);
                self.us(*slot);
                self.bool(*boxed);
                self.opt_expr(init.as_ref())?;
                self.conv(conv)?;
                self.value(default)?;
                self.iv(*cost);
                self.bool(*box_charge);
            }
            Stmt::Global {
                index,
                init,
                conv,
                cost,
            } => {
                self.u8(4);
                self.us(*index);
                self.opt_expr(init.as_ref())?;
                self.conv(conv)?;
                self.iv(*cost);
            }
            Stmt::Return(e, c) => {
                self.u8(5);
                self.opt_expr(e.as_ref())?;
                self.iv(*c);
            }
            Stmt::ReturnOpt(e, c) => {
                self.u8(6);
                self.opt_expr(e.as_ref())?;
                self.iv(*c);
            }
            Stmt::If(c, a, b) => {
                self.u8(7);
                self.expr(c)?;
                self.stmts(a)?;
                self.stmts(b)?;
            }
            Stmt::While(c, b) => {
                self.u8(8);
                self.expr(c)?;
                self.stmts(b)?;
            }
            Stmt::DoWhile(b, c) => {
                self.u8(9);
                self.stmts(b)?;
                self.expr(c)?;
            }
            Stmt::For {
                init,
                cond,
                incr,
                body,
            } => {
                self.u8(10);
                self.stmts(init)?;
                self.expr(cond)?;
                self.expr(incr)?;
                self.stmts(body)?;
            }
            Stmt::ForIn {
                key,
                value,
                iterable,
                decl_cost,
                fresh_boxes,
                elem_cost,
                body,
            } => {
                self.u8(11);
                match key {
                    None => self.u8(0),
                    Some(k) => {
                        self.u8(1);
                        self.place(k)?;
                    }
                }
                self.place(value)?;
                self.expr(iterable)?;
                self.iv(*decl_cost);
                self.us(fresh_boxes.len());
                for b in fresh_boxes {
                    self.us(*b);
                }
                self.iv(*elem_cost);
                self.stmts(body)?;
            }
            Stmt::Switch {
                subject,
                subject_cost,
                clauses,
                shape,
            } => {
                self.u8(12);
                self.expr(subject)?;
                self.iv(*subject_cost);
                self.us(clauses.len());
                for c in clauses {
                    self.exprs(&c.labels)?;
                    self.iv(c.test_cost);
                    self.bool(c.is_default);
                    self.stmts(&c.body)?;
                }
                match shape {
                    SwitchShape::Int { table, guarded } => {
                        self.u8(0);
                        self.us(table.len());
                        for (k, i) in table {
                            self.iv(*k);
                            self.us(*i);
                        }
                        self.bool(*guarded);
                    }
                    SwitchShape::Str { table, guarded } => {
                        self.u8(1);
                        self.us(table.len());
                        for (k, i) in table {
                            self.str(k);
                            self.us(*i);
                        }
                        self.bool(*guarded);
                    }
                    SwitchShape::Chain => self.u8(2),
                }
            }
            Stmt::Break => self.u8(13),
            Stmt::Continue => self.u8(14),
            Stmt::Block(b) => {
                self.u8(15);
                self.stmts(b)?;
            }
        }
        Ok(())
    }

    fn place(&mut self, p: &Place) -> R<()> {
        match p {
            Place::Local(s, c) => self.slot_conv(0, *s, c)?,
            Place::Boxed(s, c) => self.slot_conv(1, *s, c)?,
            Place::Capture(s, c) => self.slot_conv(2, *s, c)?,
            Place::Global(s, c) => self.slot_conv(3, *s, c)?,
            Place::ThisField(n) => {
                self.u8(4);
                self.str(n);
            }
            Place::Static(c, n) => {
                self.u8(5);
                self.us(*c);
                self.str(n);
            }
            Place::Index(o, k, kc, ec) => {
                self.u8(6);
                self.expr(o)?;
                self.expr(k)?;
                self.conv(kc)?;
                self.conv(ec)?;
            }
            Place::Member(o, n) => {
                self.u8(7);
                self.expr(o)?;
                self.str(n);
            }
            Place::Invalid => self.u8(8),
        }
        Ok(())
    }

    fn slot_conv(&mut self, tag: u8, s: usize, c: &Conv) -> R<()> {
        self.u8(tag);
        self.us(s);
        self.conv(c)
    }

    fn exprs(&mut self, xs: &[Expr]) -> R<()> {
        self.us(xs.len());
        for x in xs {
            self.expr(x)?;
        }
        Ok(())
    }

    fn pairs(&mut self, xs: &[(Expr, Expr)]) -> R<()> {
        self.us(xs.len());
        for (a, b) in xs {
            self.expr(a)?;
            self.expr(b)?;
        }
        Ok(())
    }

    fn callee(&mut self, c: &Callee) -> R<()> {
        match c {
            Callee::User(f) => {
                self.u8(0);
                self.us(*f);
            }
            Callee::System(d) => {
                self.u8(1);
                self.fn_def(d)?;
            }
            Callee::Host(id) => {
                self.u8(2);
                self.u32(id.0);
            }
            Callee::Value(e) => {
                self.u8(3);
                self.expr(e)?;
            }
            Callee::Method(o, n, a, b, c) => {
                self.u8(4);
                self.expr(o)?;
                self.str(n);
                self.bool(*a);
                self.bool(*b);
                self.bool(*c);
            }
            Callee::ThisMethod(c, n) => self.class_name(5, *c, n),
            Callee::SuperMethod(c, n) => self.class_name(6, *c, n),
            Callee::Static(c, n) => self.class_name(7, *c, n),
            Callee::Namespace(d) => {
                self.u8(8);
                self.fn_def(d)?;
            }
            Callee::ThisClassStatic(c, n) => self.class_name(9, *c, n),
            Callee::Index(o, k) => {
                self.u8(10);
                self.expr(o)?;
                self.expr(k)?;
            }
            Callee::SuperCtor(c) => {
                self.u8(11);
                self.us(*c);
            }
            Callee::New(c) => {
                self.u8(12);
                self.us(*c);
            }
            Callee::NewBuiltin(b) => {
                self.u8(13);
                self.builtin(*b)?;
            }
            Callee::Overloads(cases) => {
                self.u8(14);
                self.us(cases.len());
                for case in cases {
                    self.us(case.kinds.len());
                    for k in &case.kinds {
                        self.u8(match k {
                            None => 0,
                            Some(NumKind::Int) => 1,
                            Some(NumKind::Real) => 2,
                            Some(NumKind::Big) => 3,
                        });
                    }
                    self.us(case.func);
                }
            }
        }
        Ok(())
    }

    fn class_name(&mut self, tag: u8, c: usize, n: &str) {
        self.u8(tag);
        self.us(c);
        self.str(n);
    }

    fn expr(&mut self, e: &Expr) -> R<()> {
        stacker::maybe_grow(64 * 1024, 1024 * 1024, || self.expr_inner(e))
    }

    fn unary(&mut self, tag: u8, x: &Expr) -> R<()> {
        self.u8(tag);
        self.expr(x)
    }

    fn binary(&mut self, tag: u8, a: &Expr, b: &Expr) -> R<()> {
        self.u8(tag);
        self.expr(a)?;
        self.expr(b)
    }

    fn with_conv(&mut self, tag: u8, x: &Expr, c: &Conv) -> R<()> {
        self.u8(tag);
        self.expr(x)?;
        self.conv(c)
    }

    fn expr_inner(&mut self, e: &Expr) -> R<()> {
        match e {
            Expr::Const(v) => {
                self.u8(0);
                self.value(v)?;
            }
            Expr::BigLit(b) => {
                self.u8(1);
                self.bytes(&b.to_signed_bytes_le());
            }
            Expr::Local(s) => self.class_like(2, *s),
            Expr::Boxed(s) => self.class_like(3, *s),
            Expr::Capture(s) => self.class_like(4, *s),
            Expr::Global(s) => self.class_like(5, *s),
            Expr::This => self.u8(6),
            Expr::Required(x) => self.unary(7, x)?,
            Expr::SuperThis => self.u8(8),
            Expr::ThisField(n) => {
                self.u8(9);
                self.str(n);
            }
            Expr::Static(c, n) => self.class_name(10, *c, n),
            Expr::FuncValue(f) => self.class_like(11, *f),
            Expr::SystemValue(name) => {
                self.u8(12);
                match FUNCTIONS.iter().position(|d| d.name == *name) {
                    Some(i) => self.us(i),
                    None => {
                        return Err(CodecError(format!(
                            "library function {name} is not registered"
                        )));
                    }
                }
            }
            Expr::HostValue(h) => {
                self.u8(13);
                if self.first(|w| &mut w.hosts, Rc::as_ptr(h)) {
                    self.u32(h.id.0);
                    self.str(&h.name);
                    self.us(h.min);
                    self.us(h.max);
                    self.iv(h.cost);
                }
            }
            Expr::ClassValue(c) => self.class_like(14, *c),
            Expr::ThisClass(c) => self.class_like(15, *c),
            Expr::BuiltinClass(b) => {
                self.u8(16);
                self.builtin(*b)?;
            }
            Expr::MethodValue(c, n, s) => {
                self.class_name(17, *c, n);
                self.bool(*s);
            }
            Expr::Closure(f, caps) => {
                self.u8(18);
                self.us(*f);
                self.us(caps.len());
                for c in caps {
                    match c {
                        CapSrc::Slot(s) => {
                            self.u8(0);
                            self.us(*s);
                        }
                        CapSrc::Capture(s) => {
                            self.u8(1);
                            self.us(*s);
                        }
                    }
                }
            }
            Expr::Array(xs) => {
                self.u8(19);
                self.exprs(xs)?;
            }
            Expr::Map(xs) => {
                self.u8(20);
                self.pairs(xs)?;
            }
            Expr::LegacyArray(xs) => {
                self.u8(21);
                self.exprs(xs)?;
            }
            Expr::LegacyMap(xs) => {
                self.u8(22);
                self.pairs(xs)?;
            }
            Expr::Set(es) => {
                self.u8(23);
                self.us(es.len());
                for x in es {
                    match x {
                        SetElem::Value(v) => {
                            self.u8(0);
                            self.expr(v)?;
                        }
                        SetElem::Range(a, b) => {
                            self.u8(1);
                            self.expr(a)?;
                            self.expr(b)?;
                        }
                    }
                }
            }
            Expr::Interval {
                lower,
                upper,
                left_closed,
                right_closed,
                kind,
            } => {
                self.u8(24);
                self.opt_box(lower)?;
                self.opt_box(upper)?;
                self.bool(*left_closed);
                self.bool(*right_closed);
                self.u8(index_of(&INTERVAL_KINDS, kind, "an interval kind")?);
            }
            Expr::Object(fs) => {
                self.u8(25);
                self.us(fs.len());
                for (n, x) in fs {
                    self.str(n);
                    self.expr(x)?;
                }
            }
            Expr::Unary(op, x) => {
                self.u8(26);
                self.u8(index_of(&UN_OPS, op, "a unary operator")?);
                self.expr(x)?;
            }
            Expr::Binary(op, a, b) => {
                self.u8(27);
                self.u8(index_of(&BIN_OPS, op, "a binary operator")?);
                self.expr(a)?;
                self.expr(b)?;
            }
            Expr::And(a, b) => self.binary(28, a, b)?,
            Expr::Or(a, b) => self.binary(29, a, b)?,
            Expr::Coalesce(a, b) => self.binary(30, a, b)?,
            Expr::Elvis(a, b) => self.binary(31, a, b)?,
            Expr::Ternary(c, a, b) => {
                self.u8(32);
                self.expr(c)?;
                self.expr(a)?;
                self.expr(b)?;
            }
            Expr::Charge(x, n) => {
                self.unary(33, x)?;
                self.iv(*n);
            }
            Expr::Assign(p, v) => {
                self.u8(34);
                self.place(p)?;
                self.expr(v)?;
            }
            Expr::Compound(op, p, v) => {
                self.u8(35);
                self.u8(index_of(&ASSIGN_OPS, op, "an assignment operator")?);
                self.place(p)?;
                self.expr(v)?;
            }
            Expr::CoalesceAssign(p, v) => {
                self.u8(36);
                self.place(p)?;
                self.expr(v)?;
            }
            Expr::IncDec { place, inc, prefix } => {
                self.u8(37);
                self.place(place)?;
                self.bool(*inc);
                self.bool(*prefix);
            }
            Expr::Call(c, args) => {
                self.u8(38);
                self.callee(c)?;
                self.exprs(args)?;
            }
            Expr::Index(o, k, opt, c) => {
                self.u8(39);
                self.expr(o)?;
                self.expr(k)?;
                self.bool(*opt);
                self.conv(c)?;
            }
            Expr::Slice(o, a, b, c, opt) => {
                self.u8(40);
                self.expr(o)?;
                self.opt_box(a)?;
                self.opt_box(b)?;
                self.opt_box(c)?;
                self.bool(*opt);
            }
            Expr::Member(o, n, opt) => {
                self.unary(41, o)?;
                self.str(n);
                self.bool(*opt);
            }
            Expr::Cast(x, c) => self.with_conv(42, x, c)?,
            Expr::Low64(x) => self.unary(43, x)?,
            Expr::As(x, c) => self.with_conv(44, x, c)?,
            Expr::ArgCast(x, c, site) => {
                self.with_conv(59, x, c)?;
                self.u32(*site);
            }
            Expr::CheckElem(x, c) => self.with_conv(45, x, c)?,
            Expr::NonNull(x, c) => self.with_conv(46, x, c)?,
            Expr::Unbox(x, c) => self.with_conv(47, x, c)?,
            Expr::IsNullFalse => self.u8(48),
            Expr::Template(xs) => {
                self.u8(49);
                self.exprs(xs)?;
            }
            Expr::Match(x, arms) => {
                self.unary(50, x)?;
                self.us(arms.len());
                for (labels, v) in arms {
                    match labels {
                        None => self.u8(0),
                        Some(ls) => {
                            self.u8(1);
                            self.exprs(ls)?;
                        }
                    }
                    self.expr(v)?;
                }
            }
            Expr::Left(x) => self.unary(51, x)?,
            Expr::Copy(x) => self.unary(52, x)?,
            Expr::CopyResult(x) => self.unary(53, x)?,
            Expr::Alias(p, s) => {
                self.u8(54);
                self.place(p)?;
                self.us(*s);
            }
            Expr::TypedTarget(x, t) => {
                self.unary(55, x)?;
                self.u8(index_of(&TYPED_TARGETS, t, "a typed target")?);
            }
            Expr::CellReturn(x) => self.unary(56, x)?,
            Expr::PassReturn(x) => self.unary(57, x)?,
            Expr::RefArg(p) => {
                self.u8(58);
                self.place(p)?;
            }
        }
        Ok(())
    }

    fn class_like(&mut self, tag: u8, x: usize) {
        self.u8(tag);
        self.us(x);
    }
}

// ---------------------------------------------------------------------------------------------
// Reader

/// Decodes values from bytes.
pub(crate) struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    strings: Vec<LStr>,
    bigs: Vec<Value>,
    hosts: Vec<Rc<HostFn>>,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(buf: &'a [u8]) -> Reader<'a> {
        Reader {
            buf,
            pos: 0,
            strings: Vec::new(),
            bigs: Vec::new(),
            hosts: Vec::new(),
        }
    }

    pub(crate) fn at_end(&self) -> bool {
        self.pos == self.buf.len()
    }

    fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    pub(crate) fn u8(&mut self) -> R<u8> {
        let Some(&b) = self.buf.get(self.pos) else {
            return bad("unexpected end");
        };
        self.pos += 1;
        Ok(b)
    }

    pub(crate) fn bool(&mut self) -> R<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => bad("boolean"),
        }
    }

    pub(crate) fn uv(&mut self) -> R<u64> {
        let mut x = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.u8()?;
            x |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(x);
            }
        }
        bad("integer")
    }

    pub(crate) fn us(&mut self) -> R<usize> {
        usize::try_from(self.uv()?).or_else(|_| bad("size"))
    }

    pub(crate) fn u32(&mut self) -> R<u32> {
        u32::try_from(self.uv()?).or_else(|_| bad("32-bit integer"))
    }

    pub(crate) fn iv(&mut self) -> R<i64> {
        let z = self.uv()?;
        Ok(((z >> 1) as i64) ^ -((z & 1) as i64))
    }

    /// A length, at most the bytes left (every element takes at least one byte).
    pub(crate) fn len(&mut self) -> R<usize> {
        let n = self.us()?;
        if n > self.remaining() {
            return bad("length");
        }
        Ok(n)
    }

    pub(crate) fn bytes(&mut self) -> R<&'a [u8]> {
        let n = self.len()?;
        let b = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(b)
    }

    pub(crate) fn str(&mut self) -> R<String> {
        match std::str::from_utf8(self.bytes()?) {
            Ok(s) => Ok(s.to_owned()),
            Err(_) => bad("string"),
        }
    }

    fn strings(&mut self) -> R<Vec<String>> {
        let n = self.len()?;
        (0..n).map(|_| self.str()).collect()
    }

    fn opt_us(&mut self) -> R<Option<usize>> {
        Ok(if self.bool()? { Some(self.us()?) } else { None })
    }

    fn pick<T: Copy>(&mut self, all: &[T], what: &str) -> R<T> {
        match all.get(usize::from(self.u8()?)) {
            Some(&x) => Ok(x),
            None => bad(what),
        }
    }

    /// A shared object: `Ok(None)` when it follows, else the index of an earlier one.
    fn shared(&mut self, count: usize) -> R<Option<usize>> {
        match self.uv()? {
            0 => Ok(None),
            i if (i as usize) <= count => Ok(Some(i as usize - 1)),
            _ => bad("shared reference"),
        }
    }

    fn lstr(&mut self) -> R<LStr> {
        if let Some(i) = self.shared(self.strings.len())? {
            return Ok(self.strings[i].clone());
        }
        let n = self.len()?;
        let mut units = Vec::with_capacity(n);
        for _ in 0..n {
            match u16::try_from(self.uv()?) {
                Ok(u) => units.push(u),
                Err(_) => return bad("string unit"),
            }
        }
        let s = LStr::from_units(units);
        self.strings.push(s.clone());
        Ok(s)
    }

    fn value(&mut self) -> R<Value> {
        Ok(match self.u8()? {
            0 => Value::Null,
            1 => Value::Bool(self.bool()?),
            2 => Value::Int(self.iv()?),
            3 => {
                let Some(b) = self.buf.get(self.pos..self.pos + 8) else {
                    return bad("real");
                };
                self.pos += 8;
                let mut a = [0u8; 8];
                a.copy_from_slice(b);
                Value::Real(f64::from_bits(u64::from_le_bytes(a)))
            }
            4 => {
                if let Some(i) = self.shared(self.bigs.len())? {
                    return Ok(self.bigs[i].clone());
                }
                let b = num_bigint::BigInt::from_signed_bytes_le(self.bytes()?);
                let Ok(v) = Value::big(&Ram::unlimited(), b) else {
                    return bad("big integer");
                };
                self.bigs.push(v.clone());
                v
            }
            5 => Value::Str(self.lstr()?),
            _ => return bad("constant"),
        })
    }

    fn fn_def(&mut self) -> R<&'static FnDef> {
        match FUNCTIONS.get(self.us()?) {
            Some(d) => Ok(d),
            None => bad("library function"),
        }
    }

    fn builtin(&mut self) -> R<BuiltinClass> {
        self.pick(&BuiltinClass::ALL, "built-in class")
    }

    pub(crate) fn program(&mut self) -> R<Program> {
        let n = self.len()?;
        let funcs = (0..n).map(|_| self.func()).collect::<R<Vec<_>>>()?;
        let n = self.len()?;
        let classes = (0..n).map(|_| self.class()).collect::<R<Vec<_>>>()?;
        let globals = self.us()?;
        let n = self.len()?;
        let global_defaults = (0..n).map(|_| self.value()).collect::<R<Vec<_>>>()?;
        Ok(Program {
            funcs,
            classes,
            globals,
            global_defaults,
            files: self.strings()?,
        })
    }

    fn func(&mut self) -> R<Func> {
        let name = self.str()?;
        let kind = self.pick(&FUNC_KINDS, "function kind")?;
        let n = self.len()?;
        let mut params = Vec::with_capacity(n);
        for _ in 0..n {
            params.push(Param {
                slot: self.us()?,
                boxed: self.bool()?,
                conv: self.conv()?,
                default: if self.bool()? {
                    Some((self.expr()?, self.iv()?))
                } else {
                    None
                },
                copy: self.bool()?,
                by_ref: self.bool()?,
            });
        }
        Ok(Func {
            name,
            kind,
            params,
            slots: self.us()?,
            body: self.stmts()?,
            ret: self.conv()?,
            ret_default: self.value()?,
        })
    }

    fn class(&mut self) -> R<Class> {
        let name = self.str()?;
        let parent = self.opt_us()?;
        let mut fields = [Vec::new(), Vec::new()];
        for fs in &mut fields {
            let n = self.len()?;
            for _ in 0..n {
                fs.push(self.field()?);
            }
        }
        let mut methods = [Vec::new(), Vec::new(), Vec::new()];
        for ms in &mut methods {
            let n = self.len()?;
            for _ in 0..n {
                ms.push(MethodDef {
                    name: self.str()?,
                    min: self.us()?,
                    max: self.us()?,
                    func: self.us()?,
                    visibility: self.pick(&VISIBILITIES, "visibility")?,
                });
            }
        }
        let [fields, static_fields] = fields;
        let [methods, static_methods, constructors] = methods;
        Ok(Class {
            name,
            parent,
            fields,
            static_fields,
            methods,
            static_methods,
            constructors,
        })
    }

    fn field(&mut self) -> R<FieldDef> {
        Ok(FieldDef {
            name: self.str()?,
            conv: self.conv()?,
            content_conv: self.conv()?,
            init_conv: self.conv()?,
            init: self.opt_expr()?,
            default: self.value()?,
            visibility: self.pick(&VISIBILITIES, "visibility")?,
            is_final: self.bool()?,
            constant: if self.bool()? {
                Some(self.value()?)
            } else {
                None
            },
        })
    }

    fn conv(&mut self) -> R<Conv> {
        stacker::maybe_grow(64 * 1024, 1024 * 1024, || self.conv_inner())
    }

    fn conv_inner(&mut self) -> R<Conv> {
        let tag = self.u8()?;
        if tag == 0 {
            return Ok(Conv::None);
        }
        if tag == 15 {
            return Ok(Conv::Null);
        }
        let n = self.bool()?;
        Ok(match tag {
            1 => Conv::Int(n),
            2 => Conv::Real(n),
            3 => Conv::Bool(n),
            4 => Conv::Big(n),
            5 => Conv::Str(n),
            6 => Conv::Array(n, Box::new(self.conv()?)),
            7 => Conv::Map(n, Box::new(self.conv()?), Box::new(self.conv()?)),
            8 => Conv::Set(n, Box::new(self.conv()?)),
            9 => Conv::Interval(n),
            10 => Conv::Object(n),
            11 => Conv::Function(n),
            12 => Conv::ClassValue(n),
            13 => Conv::Instance(n, self.us()?),
            14 => {
                let k = self.len()?;
                Conv::Union(n, (0..k).map(|_| self.conv()).collect::<R<_>>()?)
            }
            _ => return bad("conversion"),
        })
    }

    fn stmts(&mut self) -> R<Vec<Stmt>> {
        let n = self.len()?;
        (0..n).map(|_| self.stmt()).collect()
    }

    fn opt_expr(&mut self) -> R<Option<Expr>> {
        Ok(if self.bool()? {
            Some(self.expr()?)
        } else {
            None
        })
    }

    fn opt_box(&mut self) -> R<Option<Box<Expr>>> {
        Ok(self.opt_expr()?.map(Box::new))
    }

    fn bx(&mut self) -> R<Box<Expr>> {
        Ok(Box::new(self.expr()?))
    }

    fn stmt(&mut self) -> R<Stmt> {
        stacker::maybe_grow(64 * 1024, 1024 * 1024, || self.stmt_inner())
    }

    fn stmt_inner(&mut self) -> R<Stmt> {
        Ok(match self.u8()? {
            0 => Stmt::Line(self.u32()?, self.u32()?),
            1 => Stmt::Expr(self.expr()?, self.iv()?),
            2 => Stmt::Result(self.expr()?, self.iv()?),
            3 => Stmt::Decl {
                slot: self.us()?,
                boxed: self.bool()?,
                init: self.opt_expr()?,
                conv: self.conv()?,
                default: self.value()?,
                cost: self.iv()?,
                box_charge: self.bool()?,
            },
            4 => Stmt::Global {
                index: self.us()?,
                init: self.opt_expr()?,
                conv: self.conv()?,
                cost: self.iv()?,
            },
            5 => Stmt::Return(self.opt_expr()?, self.iv()?),
            6 => Stmt::ReturnOpt(self.opt_expr()?, self.iv()?),
            7 => Stmt::If(self.expr()?, self.stmts()?, self.stmts()?),
            8 => Stmt::While(self.expr()?, self.stmts()?),
            9 => Stmt::DoWhile(self.stmts()?, self.expr()?),
            10 => Stmt::For {
                init: self.stmts()?,
                cond: self.expr()?,
                incr: self.expr()?,
                body: self.stmts()?,
            },
            11 => Stmt::ForIn {
                key: if self.bool()? {
                    Some(self.place()?)
                } else {
                    None
                },
                value: self.place()?,
                iterable: self.expr()?,
                decl_cost: self.iv()?,
                fresh_boxes: {
                    let n = self.len()?;
                    (0..n).map(|_| self.us()).collect::<R<_>>()?
                },
                elem_cost: self.iv()?,
                body: self.stmts()?,
            },
            12 => {
                let subject = self.expr()?;
                let subject_cost = self.iv()?;
                let n = self.len()?;
                let mut clauses = Vec::with_capacity(n);
                for _ in 0..n {
                    clauses.push(SwitchClause {
                        labels: self.exprs()?,
                        test_cost: self.iv()?,
                        is_default: self.bool()?,
                        body: self.stmts()?,
                    });
                }
                let shape = match self.u8()? {
                    0 => {
                        let n = self.len()?;
                        let table = (0..n)
                            .map(|_| Ok((self.iv()?, self.us()?)))
                            .collect::<R<_>>()?;
                        SwitchShape::Int {
                            table,
                            guarded: self.bool()?,
                        }
                    }
                    1 => {
                        let n = self.len()?;
                        let table = (0..n)
                            .map(|_| Ok((self.str()?, self.us()?)))
                            .collect::<R<_>>()?;
                        SwitchShape::Str {
                            table,
                            guarded: self.bool()?,
                        }
                    }
                    2 => SwitchShape::Chain,
                    _ => return bad("switch shape"),
                };
                Stmt::Switch {
                    subject,
                    subject_cost,
                    clauses,
                    shape,
                }
            }
            13 => Stmt::Break,
            14 => Stmt::Continue,
            15 => Stmt::Block(self.stmts()?),
            _ => return bad("statement"),
        })
    }

    fn place(&mut self) -> R<Place> {
        Ok(match self.u8()? {
            0 => Place::Local(self.us()?, self.conv()?),
            1 => Place::Boxed(self.us()?, self.conv()?),
            2 => Place::Capture(self.us()?, self.conv()?),
            3 => Place::Global(self.us()?, self.conv()?),
            4 => Place::ThisField(self.str()?),
            5 => Place::Static(self.us()?, self.str()?),
            6 => Place::Index(self.bx()?, self.bx()?, self.conv()?, self.conv()?),
            7 => Place::Member(self.bx()?, self.str()?),
            8 => Place::Invalid,
            _ => return bad("place"),
        })
    }

    fn exprs(&mut self) -> R<Vec<Expr>> {
        let n = self.len()?;
        (0..n).map(|_| self.expr()).collect()
    }

    fn pairs(&mut self) -> R<Vec<(Expr, Expr)>> {
        let n = self.len()?;
        (0..n).map(|_| Ok((self.expr()?, self.expr()?))).collect()
    }

    fn callee(&mut self) -> R<Callee> {
        Ok(match self.u8()? {
            0 => Callee::User(self.us()?),
            1 => Callee::System(self.fn_def()?),
            2 => Callee::Host(FnId(self.u32()?)),
            3 => Callee::Value(self.bx()?),
            4 => Callee::Method(
                self.bx()?,
                self.str()?,
                self.bool()?,
                self.bool()?,
                self.bool()?,
            ),
            5 => Callee::ThisMethod(self.us()?, self.str()?),
            6 => Callee::SuperMethod(self.us()?, self.str()?),
            7 => Callee::Static(self.us()?, self.str()?),
            8 => Callee::Namespace(self.fn_def()?),
            9 => Callee::ThisClassStatic(self.us()?, self.str()?),
            10 => Callee::Index(self.bx()?, self.bx()?),
            11 => Callee::SuperCtor(self.us()?),
            12 => Callee::New(self.us()?),
            13 => Callee::NewBuiltin(self.builtin()?),
            14 => {
                let n = self.len()?;
                let mut cases = Vec::with_capacity(n);
                for _ in 0..n {
                    let k = self.len()?;
                    let kinds = (0..k)
                        .map(|_| {
                            Ok(match self.u8()? {
                                0 => None,
                                1 => Some(NumKind::Int),
                                2 => Some(NumKind::Real),
                                3 => Some(NumKind::Big),
                                _ => return bad("overload kind"),
                            })
                        })
                        .collect::<R<Vec<_>>>()?;
                    cases.push(OverloadCase {
                        kinds,
                        func: self.us()?,
                    });
                }
                Callee::Overloads(cases)
            }
            _ => return bad("callee"),
        })
    }

    fn expr(&mut self) -> R<Expr> {
        stacker::maybe_grow(64 * 1024, 1024 * 1024, || self.expr_inner())
    }

    fn expr_inner(&mut self) -> R<Expr> {
        Ok(match self.u8()? {
            0 => Expr::Const(self.value()?),
            1 => Expr::BigLit(num_bigint::BigInt::from_signed_bytes_le(self.bytes()?)),
            2 => Expr::Local(self.us()?),
            3 => Expr::Boxed(self.us()?),
            4 => Expr::Capture(self.us()?),
            5 => Expr::Global(self.us()?),
            6 => Expr::This,
            7 => Expr::Required(self.bx()?),
            8 => Expr::SuperThis,
            9 => Expr::ThisField(self.str()?),
            10 => Expr::Static(self.us()?, self.str()?),
            11 => Expr::FuncValue(self.us()?),
            12 => Expr::SystemValue(self.fn_def()?.name),
            13 => {
                if let Some(i) = self.shared(self.hosts.len())? {
                    return Ok(Expr::HostValue(self.hosts[i].clone()));
                }
                let h = Rc::new(HostFn {
                    id: FnId(self.u32()?),
                    name: self.str()?,
                    min: self.us()?,
                    max: self.us()?,
                    cost: self.iv()?,
                });
                self.hosts.push(h.clone());
                Expr::HostValue(h)
            }
            14 => Expr::ClassValue(self.us()?),
            15 => Expr::ThisClass(self.us()?),
            16 => Expr::BuiltinClass(self.builtin()?),
            17 => Expr::MethodValue(self.us()?, self.str()?, self.bool()?),
            18 => {
                let f = self.us()?;
                let n = self.len()?;
                let mut caps = Vec::with_capacity(n);
                for _ in 0..n {
                    caps.push(match self.u8()? {
                        0 => CapSrc::Slot(self.us()?),
                        1 => CapSrc::Capture(self.us()?),
                        _ => return bad("capture"),
                    });
                }
                Expr::Closure(f, caps)
            }
            19 => Expr::Array(self.exprs()?),
            20 => Expr::Map(self.pairs()?),
            21 => Expr::LegacyArray(self.exprs()?),
            22 => Expr::LegacyMap(self.pairs()?),
            23 => {
                let n = self.len()?;
                let mut es = Vec::with_capacity(n);
                for _ in 0..n {
                    es.push(match self.u8()? {
                        0 => SetElem::Value(self.expr()?),
                        1 => SetElem::Range(self.expr()?, self.expr()?),
                        _ => return bad("set element"),
                    });
                }
                Expr::Set(es)
            }
            24 => Expr::Interval {
                lower: self.opt_box()?,
                upper: self.opt_box()?,
                left_closed: self.bool()?,
                right_closed: self.bool()?,
                kind: self.pick(&INTERVAL_KINDS, "interval kind")?,
            },
            25 => {
                let n = self.len()?;
                let fs = (0..n)
                    .map(|_| Ok((self.str()?, self.expr()?)))
                    .collect::<R<_>>()?;
                Expr::Object(fs)
            }
            26 => Expr::Unary(self.pick(&UN_OPS, "unary operator")?, self.bx()?),
            27 => Expr::Binary(
                self.pick(&BIN_OPS, "binary operator")?,
                self.bx()?,
                self.bx()?,
            ),
            28 => Expr::And(self.bx()?, self.bx()?),
            29 => Expr::Or(self.bx()?, self.bx()?),
            30 => Expr::Coalesce(self.bx()?, self.bx()?),
            31 => Expr::Elvis(self.bx()?, self.bx()?),
            32 => Expr::Ternary(self.bx()?, self.bx()?, self.bx()?),
            33 => Expr::Charge(self.bx()?, self.iv()?),
            34 => Expr::Assign(Box::new(self.place()?), self.bx()?),
            35 => Expr::Compound(
                self.pick(&ASSIGN_OPS, "assignment operator")?,
                Box::new(self.place()?),
                self.bx()?,
            ),
            36 => Expr::CoalesceAssign(Box::new(self.place()?), self.bx()?),
            37 => Expr::IncDec {
                place: Box::new(self.place()?),
                inc: self.bool()?,
                prefix: self.bool()?,
            },
            38 => Expr::Call(self.callee()?, self.exprs()?),
            39 => Expr::Index(self.bx()?, self.bx()?, self.bool()?, self.conv()?),
            40 => Expr::Slice(
                self.bx()?,
                self.opt_box()?,
                self.opt_box()?,
                self.opt_box()?,
                self.bool()?,
            ),
            41 => Expr::Member(self.bx()?, self.str()?, self.bool()?),
            42 => Expr::Cast(self.bx()?, self.conv()?),
            43 => Expr::Low64(self.bx()?),
            44 => Expr::As(self.bx()?, self.conv()?),
            45 => Expr::CheckElem(self.bx()?, self.conv()?),
            46 => Expr::NonNull(self.bx()?, self.conv()?),
            47 => Expr::Unbox(self.bx()?, self.conv()?),
            48 => Expr::IsNullFalse,
            49 => Expr::Template(self.exprs()?),
            50 => {
                let x = self.bx()?;
                let n = self.len()?;
                let mut arms = Vec::with_capacity(n);
                for _ in 0..n {
                    let labels = if self.bool()? {
                        Some(self.exprs()?)
                    } else {
                        None
                    };
                    arms.push((labels, self.expr()?));
                }
                Expr::Match(x, arms)
            }
            51 => Expr::Left(self.bx()?),
            52 => Expr::Copy(self.bx()?),
            53 => Expr::CopyResult(self.bx()?),
            54 => Expr::Alias(Box::new(self.place()?), self.us()?),
            55 => Expr::TypedTarget(self.bx()?, self.pick(&TYPED_TARGETS, "typed target")?),
            56 => Expr::CellReturn(self.bx()?),
            57 => Expr::PassReturn(self.bx()?),
            58 => Expr::RefArg(Box::new(self.place()?)),
            59 => Expr::ArgCast(self.bx()?, self.conv()?, self.u32()?),
            _ => return bad("expression"),
        })
    }
}

/// Encodes a program (with its own sharing tables).
pub fn encode(program: &Program) -> Result<Vec<u8>, CodecError> {
    let mut w = Writer::default();
    w.program(program)?;
    Ok(w.buf)
}

/// Decodes a program [`encode`] wrote.
pub fn decode(bytes: &[u8]) -> Result<Program, CodecError> {
    let mut r = Reader::new(bytes);
    let p = r.program()?;
    if !r.at_end() {
        return bad("trailing bytes");
    }
    Ok(p)
}
