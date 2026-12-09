//! Static facts the code generator relies on: which IR nodes are handed whole to the
//! interpreter, and which plain locals always hold a scalar of one kind (kept in machine
//! registers instead of the interpreter's frame).
//!
//! A plain local is *native* when it is not captured, is never touched by a node handed to the
//! interpreter (which reads and writes the frame), and every store into it (declarations,
//! assignments, compound assignments, `++`/`--`, loop variables, the parameter conversion)
//! yields the same scalar kind. The kinds are computed by an optimistic fixed point over the
//! stores of the function.

use leekscript_runtime::Value;
use leekscript_vm::ir::{
    AssignOp, BinOp, Callee, CapSrc, Conv, Expr, FuncIdx, Place, Program, SetElem, Stmt, UnOp,
};

/// The statically known kind of a value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    /// Not known yet (fixed-point start).
    Bot,
    /// Always an integer.
    Int,
    /// Always a real.
    Real,
    /// Always a boolean.
    Bool,
    /// Anything.
    Any,
}

impl Kind {
    pub(crate) fn join(self, o: Kind) -> Kind {
        match (self, o) {
            (Kind::Bot, k) | (k, Kind::Bot) => k,
            (a, b) if a == b => a,
            _ => Kind::Any,
        }
    }

    pub(crate) fn scalar(self) -> bool {
        matches!(self, Kind::Int | Kind::Real | Kind::Bool)
    }

    pub(crate) fn num(self) -> bool {
        matches!(self, Kind::Int | Kind::Real)
    }
}

/// Whether `e` is evaluated whole by the interpreter (a leaf without a native form, or a
/// construct not compiled yet).
pub(crate) fn expr_fallback(e: &Expr) -> bool {
    matches!(
        e,
        Expr::BigLit(_)
            | Expr::Capture(_)
            | Expr::This
            | Expr::SuperThis
            | Expr::ThisField(_)
            | Expr::Static(..)
            | Expr::FuncValue(_)
            | Expr::SystemValue(_)
            | Expr::HostValue(_)
            | Expr::ClassValue(_)
            | Expr::ThisClass(_)
            | Expr::BuiltinClass(_)
            | Expr::MethodValue(..)
            | Expr::Closure(..)
            | Expr::Set(_)
            | Expr::Interval { .. }
            | Expr::Template(_)
            | Expr::Match(..)
            | Expr::CoalesceAssign(..)
            | Expr::Slice(..)
            | Expr::Copy(_)
            | Expr::CopyResult(_)
            | Expr::CellReturn(_)
            | Expr::PassReturn(_)
            | Expr::RefArg(_)
            | Expr::Alias(..)
            | Expr::TypedTarget(..)
    )
}

/// Whether `s` is executed whole by the interpreter.
pub(crate) fn stmt_fallback(s: &Stmt) -> bool {
    matches!(s, Stmt::Switch { .. } | Stmt::Decl { boxed: true, .. })
}

/// Calls `f` on the direct sub-expressions of a place.
fn place_children<'a>(p: &'a Place, f: &mut dyn FnMut(&'a Expr)) {
    match p {
        Place::Index(o, k, ..) => {
            f(o);
            f(k);
        }
        Place::Member(o, _) => f(o),
        _ => {}
    }
}

/// Calls `f` on the direct sub-expressions of `e` (places and callees included).
pub(crate) fn expr_children<'a>(e: &'a Expr, f: &mut dyn FnMut(&'a Expr)) {
    match e {
        Expr::Required(x)
        | Expr::Unary(_, x)
        | Expr::Charge(x, _)
        | Expr::Member(x, ..)
        | Expr::Cast(x, _)
        | Expr::Low64(x)
        | Expr::As(x, _)
        | Expr::CheckElem(x, _)
        | Expr::NonNull(x, _)
        | Expr::Unbox(x, _)
        | Expr::Left(x)
        | Expr::Copy(x)
        | Expr::CopyResult(x)
        | Expr::TypedTarget(x, _)
        | Expr::CellReturn(x)
        | Expr::PassReturn(x) => f(x),
        Expr::Array(xs) | Expr::LegacyArray(xs) | Expr::Template(xs) => xs.iter().for_each(f),
        Expr::Map(es) | Expr::LegacyMap(es) => {
            for (k, v) in es {
                f(k);
                f(v);
            }
        }
        Expr::Set(items) => {
            for it in items {
                match it {
                    SetElem::Value(x) => f(x),
                    SetElem::Range(a, b) => {
                        f(a);
                        f(b);
                    }
                }
            }
        }
        Expr::Interval { lower, upper, .. } => {
            if let Some(x) = lower {
                f(x);
            }
            if let Some(x) = upper {
                f(x);
            }
        }
        Expr::Object(fs) => fs.iter().for_each(|(_, x)| f(x)),
        Expr::Binary(_, a, b)
        | Expr::And(a, b)
        | Expr::Or(a, b)
        | Expr::Coalesce(a, b)
        | Expr::Elvis(a, b) => {
            f(a);
            f(b);
        }
        Expr::Ternary(c, a, b) => {
            f(c);
            f(a);
            f(b);
        }
        Expr::Assign(p, v) | Expr::Compound(_, p, v) | Expr::CoalesceAssign(p, v) => {
            place_children(p, f);
            f(v);
        }
        Expr::IncDec { place, .. } | Expr::RefArg(place) | Expr::Alias(place, _) => {
            place_children(place, f)
        }
        Expr::Call(callee, args) => {
            match callee {
                Callee::Value(x) | Callee::Method(x, ..) => f(x),
                Callee::Index(o, k) => {
                    f(o);
                    f(k);
                }
                _ => {}
            }
            args.iter().for_each(f);
        }
        Expr::Index(o, k, ..) => {
            f(o);
            f(k);
        }
        Expr::Slice(o, a, b, c, _) => {
            f(o);
            for x in [a, b, c].into_iter().flatten() {
                f(x);
            }
        }
        Expr::Match(s, arms) => {
            f(s);
            for (pats, v) in arms {
                if let Some(ps) = pats {
                    ps.iter().for_each(&mut *f);
                }
                f(v);
            }
        }
        _ => {}
    }
}

/// Calls `fe` on the direct expressions and `fs` on the direct sub-statements of `s`.
pub(crate) fn stmt_children<'a>(
    s: &'a Stmt,
    fe: &mut dyn FnMut(&'a Expr),
    fs: &mut dyn FnMut(&'a Stmt),
) {
    match s {
        Stmt::Line(..) | Stmt::Break | Stmt::Continue => {}
        Stmt::Expr(e, _) | Stmt::Result(e, _) => fe(e),
        Stmt::Decl { init, .. } | Stmt::Global { init, .. } => {
            if let Some(e) = init {
                fe(e);
            }
        }
        Stmt::Return(e, _) | Stmt::ReturnOpt(e, _) => {
            if let Some(e) = e {
                fe(e);
            }
        }
        Stmt::If(c, a, b) => {
            fe(c);
            a.iter().for_each(&mut *fs);
            b.iter().for_each(fs);
        }
        Stmt::While(c, body) | Stmt::DoWhile(body, c) => {
            fe(c);
            body.iter().for_each(fs);
        }
        Stmt::For {
            init,
            cond,
            incr,
            body,
        } => {
            init.iter().for_each(&mut *fs);
            fe(cond);
            fe(incr);
            body.iter().for_each(fs);
        }
        Stmt::ForIn {
            key,
            value,
            iterable,
            body,
            ..
        } => {
            if let Some(k) = key {
                place_children(k, fe);
            }
            place_children(value, fe);
            fe(iterable);
            body.iter().for_each(fs);
        }
        Stmt::Switch {
            subject, clauses, ..
        } => {
            fe(subject);
            for c in clauses {
                c.labels.iter().for_each(&mut *fe);
                c.body.iter().for_each(&mut *fs);
            }
        }
        Stmt::Block(b) => b.iter().for_each(fs),
    }
}

/// Frame slots a place names directly, and whether it is boxed.
fn place_slot(p: &Place) -> Option<(usize, bool)> {
    match p {
        Place::Local(s, _) => Some((*s, false)),
        Place::Boxed(s, _) => Some((*s, true)),
        _ => None,
    }
}

/// Calls `f(slot, boxed)` for every frame slot named by `e` itself (not its children).
fn expr_own_slots(e: &Expr, f: &mut dyn FnMut(usize, bool)) {
    match e {
        Expr::Local(s) => f(*s, false),
        Expr::Boxed(s) => f(*s, true),
        Expr::Closure(_, caps) => {
            for c in caps {
                if let CapSrc::Slot(s) = c {
                    f(*s, true);
                }
            }
        }
        Expr::Assign(p, _)
        | Expr::Compound(_, p, _)
        | Expr::CoalesceAssign(p, _)
        | Expr::IncDec { place: p, .. }
        | Expr::RefArg(p) => {
            if let Some((s, b)) = place_slot(p) {
                f(s, b);
            }
        }
        Expr::Alias(p, src) => {
            if let Some((s, _)) = place_slot(p) {
                f(s, true);
            }
            f(*src, true);
        }
        _ => {}
    }
}

/// Calls `f(slot, boxed)` for every frame slot named by `s` itself.
fn stmt_own_slots(s: &Stmt, f: &mut dyn FnMut(usize, bool)) {
    match s {
        Stmt::Decl { slot, boxed, .. } => f(*slot, *boxed),
        Stmt::ForIn {
            key,
            value,
            fresh_boxes,
            ..
        } => {
            for p in key.iter().chain(std::iter::once(value)) {
                if let Some((sl, b)) = place_slot(p) {
                    f(sl, b);
                }
            }
            for &b in fresh_boxes {
                f(b, true);
            }
        }
        _ => {}
    }
}

fn all_slots_expr(e: &Expr, f: &mut dyn FnMut(usize, bool)) {
    expr_own_slots(e, f);
    expr_children(e, &mut |c| all_slots_expr(c, f));
}

fn all_slots_stmt(s: &Stmt, f: &mut dyn FnMut(usize, bool)) {
    stmt_own_slots(s, f);
    let mut exprs: Vec<&Expr> = Vec::new();
    let mut stmts: Vec<&Stmt> = Vec::new();
    stmt_children(s, &mut |e| exprs.push(e), &mut |st| stmts.push(st));
    for e in exprs {
        all_slots_expr(e, f);
    }
    for st in stmts {
        all_slots_stmt(st, f);
    }
}

/// Frame slots that must stay in the frame: captured ones and those a node handed to the
/// interpreter can reach.
fn frame_resident(body: &[Stmt], out: &mut [bool]) {
    fn mark_expr(e: &Expr, out: &mut [bool]) {
        if expr_fallback(e) {
            all_slots_expr(e, &mut |s, _| out[s] = true);
            return;
        }
        expr_own_slots(e, &mut |s, boxed| {
            if boxed {
                out[s] = true;
            }
        });
        expr_children(e, &mut |c| mark_expr(c, out));
    }
    fn mark_stmt(s: &Stmt, out: &mut [bool]) {
        if stmt_fallback(s) {
            all_slots_stmt(s, &mut |sl, _| out[sl] = true);
            return;
        }
        stmt_own_slots(s, &mut |sl, boxed| {
            if boxed {
                out[sl] = true;
            }
        });
        let mut exprs: Vec<&Expr> = Vec::new();
        let mut stmts: Vec<&Stmt> = Vec::new();
        stmt_children(s, &mut |e| exprs.push(e), &mut |st| stmts.push(st));
        for e in exprs {
            mark_expr(e, out);
        }
        for st in stmts {
            mark_stmt(st, out);
        }
    }
    for s in body {
        mark_stmt(s, out);
    }
}

/// The kind a typed-slot conversion yields from a value of kind `k`.
pub(crate) fn conv_kind(conv: &Conv, k: Kind) -> Kind {
    let forced = |t: Kind, nullable: bool| {
        if !nullable || k.scalar() {
            t
        } else if k == Kind::Bot {
            Kind::Bot
        } else {
            Kind::Any
        }
    };
    match conv {
        Conv::None => k,
        Conv::Int(n) => forced(Kind::Int, *n),
        Conv::Real(n) => forced(Kind::Real, *n),
        Conv::Bool(n) => forced(Kind::Bool, *n),
        _ if k == Kind::Bot => Kind::Bot,
        _ => Kind::Any,
    }
}

/// The binary operator of a compound assignment (`None`: v1 forms).
pub(crate) fn assign_binop(op: AssignOp) -> Option<BinOp> {
    Some(match op {
        AssignOp::Add => BinOp::Add,
        AssignOp::Sub => BinOp::Sub,
        AssignOp::Mul => BinOp::Mul,
        AssignOp::Div => BinOp::Div,
        AssignOp::IntDiv => BinOp::IntDiv,
        AssignOp::Mod => BinOp::Mod,
        AssignOp::Pow => BinOp::Pow,
        AssignOp::Shl => BinOp::Shl,
        AssignOp::Shr => BinOp::Shr,
        AssignOp::UShr => BinOp::UShr,
        AssignOp::BitAnd => BinOp::BitAnd,
        AssignOp::BitOr => BinOp::BitOr,
        AssignOp::BitXor => BinOp::BitXor,
        AssignOp::DivV1 | AssignOp::ModV1 => return None,
    })
}

/// Whether `op` always yields a boolean.
pub(crate) fn bool_op(op: BinOp) -> bool {
    matches!(
        op,
        BinOp::Lt
            | BinOp::Le
            | BinOp::Gt
            | BinOp::Ge
            | BinOp::Eq
            | BinOp::Ne
            | BinOp::LooseEq
            | BinOp::LooseNe
            | BinOp::Xor
            | BinOp::In
            | BinOp::NotIn
            | BinOp::Instanceof
    )
}

/// The kind of `a op b` computed natively (`Any`: through the runtime).
pub(crate) fn binary_kind(op: BinOp, a: Kind, b: Kind) -> Kind {
    if bool_op(op) {
        return Kind::Bool;
    }
    if a == Kind::Bot || b == Kind::Bot {
        return Kind::Bot;
    }
    let ints = a == Kind::Int && b == Kind::Int;
    let nums = a.num() && b.num();
    match op {
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Mod | BinOp::Pow if ints => Kind::Int,
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Mod | BinOp::Pow | BinOp::Div if nums => {
            Kind::Real
        }
        BinOp::IntDiv
        | BinOp::BitAnd
        | BinOp::BitOr
        | BinOp::BitXor
        | BinOp::Shl
        | BinOp::Shr
        | BinOp::UShr
            if ints =>
        {
            Kind::Int
        }
        _ => Kind::Any,
    }
}

/// The kind of the value a user function returns (its declared return conversion, when its
/// default value has the same kind).
pub(crate) fn ret_kind(prog: &Program, f: FuncIdx) -> Kind {
    let func = &prog.funcs[f];
    match (&func.ret, &func.ret_default) {
        (Conv::Int(false), Value::Int(_)) => Kind::Int,
        (Conv::Real(false), Value::Real(_)) => Kind::Real,
        (Conv::Bool(false), Value::Bool(_)) => Kind::Bool,
        _ => Kind::Any,
    }
}

/// The kind of a native slot's value after `++`/`--`.
fn step_kind(k: Kind) -> Kind {
    match k {
        Kind::Int | Kind::Real | Kind::Bot => k,
        _ => Kind::Any,
    }
}

/// The kind of `e` given the slot kinds (only native slots are scalar).
pub(crate) fn kind<'a>(e: &'a Expr, slots: &[Kind], prog: &Program) -> Kind {
    let k = |x: &Expr| kind(x, slots, prog);
    let local = |p: &'a Place| match p {
        Place::Local(s, conv) if slots[*s] != Kind::Any => Some((*s, conv)),
        _ => None,
    };
    match e {
        Expr::Const(Value::Int(_)) => Kind::Int,
        Expr::Const(Value::Real(_)) => Kind::Real,
        Expr::Const(Value::Bool(_)) | Expr::IsNullFalse => Kind::Bool,
        Expr::Local(s) => slots[*s],
        Expr::Unary(UnOp::Not, _) | Expr::And(..) | Expr::Or(..) => Kind::Bool,
        Expr::Unary(UnOp::Neg, x) => match k(x) {
            Kind::Int | Kind::Real | Kind::Bot => k(x),
            _ => Kind::Any,
        },
        Expr::Unary(UnOp::BitNot, x) => match k(x) {
            Kind::Int | Kind::Bot => k(x),
            _ => Kind::Any,
        },
        Expr::Binary(op, a, b) => binary_kind(*op, k(a), k(b)),
        Expr::Ternary(_, a, b) | Expr::Elvis(a, b) => {
            let (ka, kb) = (k(a), k(b));
            let j = ka.join(kb);
            if j.scalar() || j == Kind::Bot {
                j
            } else {
                Kind::Any
            }
        }
        Expr::Coalesce(a, _) => match k(a) {
            ka if ka.scalar() || ka == Kind::Bot => ka,
            _ => Kind::Any,
        },
        Expr::Charge(x, _) | Expr::Left(x) | Expr::Required(x) | Expr::NonNull(x, _) => k(x),
        Expr::Cast(x, conv) => conv_kind(conv, k(x)),
        Expr::Low64(x) => match k(x) {
            Kind::Int | Kind::Bot => k(x),
            _ => Kind::Any,
        },
        Expr::Unbox(_, conv) => match conv {
            Conv::Int(_) => Kind::Int,
            Conv::Real(_) => Kind::Real,
            Conv::Bool(_) => Kind::Bool,
            _ => Kind::Any,
        },
        Expr::Assign(p, v) => match local(p) {
            Some((_, conv)) => conv_kind(conv, k(v)),
            None => Kind::Any,
        },
        Expr::Compound(op, p, v) => match local(p) {
            Some((s, _)) if compound_native(*op, slots[s], k(v)) => slots[s],
            _ => Kind::Any,
        },
        Expr::IncDec { place, .. } => match local(place) {
            Some((s, _)) => step_kind(slots[s]),
            None => Kind::Any,
        },
        Expr::Call(Callee::User(f), _) => ret_kind(prog, *f),
        _ => Kind::Any,
    }
}

/// Whether `slot op= v` on a native slot of kind `slot` is computed natively.
pub(crate) fn compound_native(op: AssignOp, slot: Kind, v: Kind) -> bool {
    let Some(bop) = assign_binop(op) else {
        return false;
    };
    if !slot.scalar() || !(v.scalar() || v == Kind::Bot) {
        return false;
    }
    binary_kind(bop, slot, v).scalar() || binary_kind(bop, slot, v) == Kind::Bot
}

/// The kind of the parameter in `slot` on entry.
fn param_kind(conv: &Conv) -> Kind {
    match conv {
        Conv::Int(false) => Kind::Int,
        Conv::Real(false) => Kind::Real,
        Conv::Bool(false) => Kind::Bool,
        _ => Kind::Any,
    }
}

/// Per-function facts.
pub(crate) struct Facts {
    /// Final kind of each slot: scalar kinds are native.
    pub(crate) slots: Vec<Kind>,
    /// Slots the compiled code may keep itself with a dynamic representation: plain locals
    /// out of reach of the interpreter that are not updated in place through a conversion.
    pub(crate) dynamic: Vec<bool>,
}

/// Calls `f(slot, conv)` for every update in place (compound assignment, `++`, `??=`) of a
/// plain local slot of `s` (recursively): only plain stores convert in compiled code.
fn local_stores<'a>(s: &'a Stmt, f: &mut dyn FnMut(usize, &'a Conv)) {
    fn place<'a>(p: &'a Place, f: &mut dyn FnMut(usize, &'a Conv)) {
        if let Place::Local(s, conv) = p {
            f(*s, conv);
        }
    }
    fn expr<'a>(e: &'a Expr, f: &mut dyn FnMut(usize, &'a Conv)) {
        match e {
            Expr::Compound(_, p, _)
            | Expr::CoalesceAssign(p, _)
            | Expr::IncDec { place: p, .. } => place(p, f),
            _ => {}
        }
        expr_children(e, &mut |c| expr(c, f));
    }
    let mut exprs: Vec<&Expr> = Vec::new();
    let mut stmts: Vec<&Stmt> = Vec::new();
    stmt_children(s, &mut |e| exprs.push(e), &mut |st| stmts.push(st));
    for e in exprs {
        expr(e, f);
    }
    for st in stmts {
        local_stores(st, f);
    }
}

/// Computes the native slots of function `fi`.
pub(crate) fn analyze(prog: &Program, fi: FuncIdx) -> Facts {
    let func = &prog.funcs[fi];
    let n = func.slots.max(1);
    let mut resident = vec![false; n];
    frame_resident(&func.body, &mut resident);
    for p in &func.params {
        if p.boxed || p.by_ref {
            resident[p.slot] = true;
        }
    }
    let mut slots: Vec<Kind> = resident
        .iter()
        .map(|&r| if r { Kind::Any } else { Kind::Bot })
        .collect();
    for p in &func.params {
        if !resident[p.slot] {
            slots[p.slot] = slots[p.slot].join(param_kind(&p.conv));
        }
    }
    // Default parameter values are evaluated by the interpreter in the frame: their slots
    // are read from the frame on entry, which is the case of every parameter.
    loop {
        loop {
            let before = slots.clone();
            let mut stores: Vec<(usize, Kind)> = Vec::new();
            for s in &func.body {
                collect_stores(s, &slots, prog, &mut stores);
            }
            for (s, k) in stores {
                if !resident[s] {
                    slots[s] = slots[s].join(k);
                }
            }
            if slots == before {
                break;
            }
        }
        // Slots never given a kind hold anything; their readers change kind, so iterate.
        let mut changed = false;
        for k in &mut slots {
            if *k == Kind::Bot {
                *k = Kind::Any;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut dynamic: Vec<bool> = resident.iter().map(|r| !r).collect();
    for s in &func.body {
        local_stores(s, &mut |slot, conv| {
            if !conv.is_none() {
                dynamic[slot] = false;
            }
        });
    }
    Facts { slots, dynamic }
}

fn collect_stores(s: &Stmt, slots: &[Kind], prog: &Program, out: &mut Vec<(usize, Kind)>) {
    match s {
        Stmt::Decl {
            slot,
            boxed: false,
            init,
            conv,
            ..
        } => {
            let k = match init {
                Some(e) => conv_kind(conv, kind(e, slots, prog)),
                None => match conv {
                    Conv::Int(false) => Kind::Int,
                    Conv::Real(false) => Kind::Real,
                    Conv::Bool(false) => Kind::Bool,
                    _ => Kind::Any,
                },
            };
            out.push((*slot, k));
        }
        Stmt::ForIn { key, value, .. } => {
            for p in key.iter().chain(std::iter::once(value)) {
                if let Place::Local(sl, conv) = p {
                    out.push((*sl, conv_kind(conv, Kind::Any)));
                }
            }
        }
        _ => {}
    }
    let mut exprs: Vec<&Expr> = Vec::new();
    let mut stmts: Vec<&Stmt> = Vec::new();
    stmt_children(s, &mut |e| exprs.push(e), &mut |st| stmts.push(st));
    for e in exprs {
        collect_expr_stores(e, slots, prog, out);
    }
    for st in stmts {
        collect_stores(st, slots, prog, out);
    }
}

fn collect_expr_stores(e: &Expr, slots: &[Kind], prog: &Program, out: &mut Vec<(usize, Kind)>) {
    match e {
        Expr::Assign(p, v) => {
            if let Place::Local(s, conv) = &**p {
                out.push((*s, conv_kind(conv, kind(v, slots, prog))));
            }
        }
        Expr::Compound(op, p, v) => {
            if let Place::Local(s, conv) = &**p {
                let kv = kind(v, slots, prog);
                let k = if compound_native(*op, slots[*s], kv) {
                    let bop = assign_binop(*op).unwrap_or(BinOp::Add);
                    conv_kind(conv, binary_kind(bop, slots[*s], kv))
                } else if slots[*s] == Kind::Bot {
                    Kind::Bot
                } else {
                    Kind::Any
                };
                out.push((*s, k));
            }
        }
        Expr::IncDec { place, .. } => {
            if let Place::Local(s, conv) = &**place {
                // Only integer and real slots are stepped natively.
                let k = match step_kind(slots[*s]) {
                    Kind::Any => Kind::Any,
                    k => conv_kind(conv, k),
                };
                out.push((*s, k));
            }
        }
        Expr::CoalesceAssign(p, _) => {
            if let Place::Local(s, _) = &**p {
                out.push((*s, Kind::Any));
            }
        }
        _ => {}
    }
    expr_children(e, &mut |c| collect_expr_stores(c, slots, prog, out));
}
