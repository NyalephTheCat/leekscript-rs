//! The lowered program: resolved slots, typed conversions and static operation charges.
//!
//! Every static charge of the operations specification (§2) is explicit in the tree:
//! statements carry the charge of their charge site (post-charges after evaluation, pre-charges
//! before), and expressions that charge internally (short-circuit operators, ternaries with
//! unequal branch costs, elvis, `match`) wrap their operands in [`Expr::Charge`]. The
//! interpreter therefore never computes static costs; a compiling backend can emit the same
//! charges at the same points.

use std::rc::Rc;

use leekscript_host::FnId;
use leekscript_runtime::Value;
use leekscript_runtime::stdlib::FnDef;
use leekscript_runtime::value::BuiltinClass;

/// Index of a function (same numbering as the analysis; 0 is the main block).
pub type FuncIdx = usize;
/// Index of a user class.
pub type ClassIdx = usize;

/// A host function referenced as a value: called through the value, it charges its fixed
/// cost, returns null when given fewer than `min` arguments and ignores extra ones (like a
/// library function value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFn {
    /// Dispatch id.
    pub id: FnId,
    /// Name (printed as `#Function name`).
    pub name: String,
    /// Minimum argument count.
    pub min: usize,
    /// Maximum argument count.
    pub max: usize,
    /// Fixed cost.
    pub cost: i64,
}

/// A whole lowered program.
#[derive(Debug, Default)]
pub struct Program {
    /// Functions, indexed like the analysis functions.
    pub funcs: Vec<Func>,
    /// User classes in declaration order.
    pub classes: Vec<Class>,
    /// Number of globals.
    pub globals: usize,
    /// The value of each global before its declaration runs (empty: all null).
    pub global_defaults: Vec<Value>,
    /// Source file names, indexed like [`Stmt::Line`]'s file (traces).
    pub files: Vec<String>,
}

/// Kind of a function body (decides the entry charges, operations §2.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FuncKind {
    /// The main block.
    Main,
    /// A named function (entry `C(1)`; defaults evaluated in the callee).
    Named,
    /// A lambda or anonymous function (entry `C(1)`).
    Lambda,
    /// A method, static method or constructor (no entry charge).
    Method,
}

/// A parameter.
#[derive(Debug)]
pub struct Param {
    /// Frame slot.
    pub slot: usize,
    /// Captured by an inner function (stored in a cell, entry `C(1)`).
    pub boxed: bool,
    /// Typed conversion applied on a direct call.
    pub conv: Conv,
    /// Default value and its static cost.
    pub default: Option<(Expr, i64)>,
    /// `@p` on a named-function parameter: the argument is shallow-copied on entry.
    pub copy: bool,
    /// v1 `@p`: the parameter aliases the caller's variable or element (legacy spec §4.2);
    /// a plain v1 parameter receives a copy instead.
    pub by_ref: bool,
}

/// A function body.
#[derive(Debug)]
pub struct Func {
    /// Name (for printing and traces).
    pub name: String,
    /// Kind.
    pub kind: FuncKind,
    /// Parameters.
    pub params: Vec<Param>,
    /// Frame size.
    pub slots: usize,
    /// Body.
    pub body: Vec<Stmt>,
    /// Conversion of returned values (declared return type).
    pub ret: Conv,
    /// Value returned when the body ends without `return` (default of the return type).
    pub ret_default: Value,
}

/// A user class.
#[derive(Debug)]
pub struct Class {
    /// Name.
    pub name: String,
    /// Parent user class.
    pub parent: Option<ClassIdx>,
    /// Own instance fields: name, conversion, initialiser.
    pub fields: Vec<FieldDef>,
    /// Own static fields.
    pub static_fields: Vec<FieldDef>,
    /// Own instance methods: (name, min, max, function, visibility).
    pub methods: Vec<MethodDef>,
    /// Own static methods.
    pub static_methods: Vec<MethodDef>,
    /// Own constructors.
    pub constructors: Vec<MethodDef>,
}

/// A field declaration.
#[derive(Debug)]
pub struct FieldDef {
    /// Name.
    pub name: String,
    /// Typed conversion of stored values (no v5 content check: the reference checks the
    /// content where it compiles a store, from the value's static type).
    pub conv: Conv,
    /// The declared type's full conversion (v5 element checks of `f += x`).
    pub content_conv: Conv,
    /// Conversion of the initialiser's value (content checks only when needed).
    pub init_conv: Conv,
    /// Initialiser (evaluated per instance, without static charge).
    pub init: Option<Expr>,
    /// Value used when there is no initialiser.
    pub default: Value,
    /// Visibility.
    pub visibility: leekscript_runtime::Visibility,
    /// `final`.
    pub is_final: bool,
    /// `static final` initialised by a literal: inlined, never re-evaluated.
    pub constant: Option<Value>,
}

/// A method or constructor.
#[derive(Debug, Clone)]
pub struct MethodDef {
    /// Name.
    pub name: String,
    /// Minimum argument count.
    pub min: usize,
    /// Maximum argument count.
    pub max: usize,
    /// Body.
    pub func: FuncIdx,
    /// Visibility.
    pub visibility: leekscript_runtime::Visibility,
}

/// Conversion applied when storing into a typed slot (semantics §3.7).
#[derive(Debug, Clone, PartialEq)]
pub enum Conv {
    /// No conversion.
    None,
    /// `integer` (`nullable`: `integer?`).
    Int(bool),
    /// `real`.
    Real(bool),
    /// `boolean`.
    Bool(bool),
    /// `big_integer`.
    Big(bool),
    /// `string` (cast check).
    Str(bool),
    /// `Array` (cast check, with the element conversion for v5 content checks).
    Array(bool, Box<Conv>),
    /// `Map`.
    Map(bool, Box<Conv>, Box<Conv>),
    /// `Set`.
    Set(bool, Box<Conv>),
    /// `Interval`.
    Interval(bool),
    /// `Object` (anonymous objects or instances).
    Object(bool),
    /// `Function` (functions and class values).
    Function(bool),
    /// `Class`.
    ClassValue(bool),
    /// A user class instance.
    Instance(bool, ClassIdx),
    /// A union of types (only checked as a v5 container element type: a slot of a union type
    /// is not converted).
    Union(bool, Vec<Conv>),
    /// `null`.
    Null,
}

impl Conv {
    /// Whether the conversion is a no-op.
    pub fn is_none(&self) -> bool {
        matches!(self, Conv::None)
    }
}

/// Where a closure takes a captured cell from, in the creating frame.
#[derive(Debug, Clone, Copy)]
pub enum CapSrc {
    /// A boxed slot of the creating frame.
    Slot(usize),
    /// A cell captured by the creating frame.
    Capture(usize),
}

/// An assignable place.
#[derive(Debug)]
pub enum Place {
    /// Plain frame slot.
    Local(usize, Conv),
    /// Boxed frame slot (captured variable).
    Boxed(usize, Conv),
    /// Cell captured from an enclosing function.
    Capture(usize, Conv),
    /// Global.
    Global(usize, Conv),
    /// Instance field of `this` (implicit), statically resolved.
    ThisField(String),
    /// Static field of a class.
    Static(ClassIdx, String),
    /// `object[key]`, with the conversions of the container's key and element types.
    Index(Box<Expr>, Box<Expr>, Conv, Conv),
    /// `object.name`.
    Member(Box<Expr>, String),
    /// Not assignable (an analysis error was reported).
    Invalid,
}

/// Unary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    /// `-x`.
    Neg,
    /// `!x`.
    Not,
    /// `~x`.
    BitNot,
}

/// Binary operators evaluated on two values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    /// `+`.
    Add,
    /// `-`.
    Sub,
    /// `*`.
    Mul,
    /// `/`.
    Div,
    /// `\`.
    IntDiv,
    /// `%`.
    Mod,
    /// `**`.
    Pow,
    /// `&`.
    BitAnd,
    /// `|`.
    BitOr,
    /// `^`.
    BitXor,
    /// `<<`.
    Shl,
    /// `>>`.
    Shr,
    /// `>>>`.
    UShr,
    /// `<`.
    Lt,
    /// `<=`.
    Le,
    /// `>`.
    Gt,
    /// `>=`.
    Ge,
    /// `==` / `===`.
    Eq,
    /// `!=` / `!==`.
    Ne,
    /// v1–3 `==`: loose equality.
    LooseEq,
    /// v1–3 `!=`.
    LooseNe,
    /// v1 `/`: division by zero logs and yields null.
    DivV1,
    /// v1 `%` on operands not statically integers: modulo by zero logs and yields null.
    ModV1,
    /// `xor`.
    Xor,
    /// `in`.
    In,
    /// `not in`.
    NotIn,
    /// `instanceof`.
    Instanceof,
    /// v4 `==` of two calls of array elements typed `integer` (`t[0](x) == t[1](x)`): the
    /// reference compares two boxed Java integers by identity (LeekScript 61c1f5f).
    BoxedEq,
}

/// Compound assignment operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    /// `+=`.
    Add,
    /// `-=`.
    Sub,
    /// `*=`.
    Mul,
    /// `/=`.
    Div,
    /// `\=`.
    IntDiv,
    /// `%=`.
    Mod,
    /// `**=`.
    Pow,
    /// `<<=`.
    Shl,
    /// `>>=`.
    Shr,
    /// `>>>=`.
    UShr,
    /// `&=`.
    BitAnd,
    /// `|=`.
    BitOr,
    /// `^=`.
    BitXor,
    /// v1 `/=` on a variable (division by zero logs and yields null).
    DivV1,
    /// v1 `%=` on a variable.
    ModV1,
}

/// Interval kind decided at compile time (semantics §7.4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntervalKind {
    /// Integer interval.
    Int,
    /// Real interval.
    Real,
    /// Decided from the bound values.
    Dynamic,
}

/// An element of a set literal.
#[derive(Debug)]
pub enum SetElem {
    /// A value.
    Value(Expr),
    /// An integer range `a..b`.
    Range(Expr, Expr),
}

/// The callee of a call.
#[derive(Debug)]
pub enum Callee {
    /// A named user function called by name.
    User(FuncIdx),
    /// A library function called by name.
    System(&'static FnDef),
    /// A host function called by name (its fixed cost is in the enclosing charge).
    Host(FnId),
    /// A value (function, class…).
    Value(Box<Expr>),
    /// `o.m(…)`: method by name on a receiver; the flags tell that a v5 built-in method was
    /// resolved statically (its cost is already static), that the call is `?.`, and that the
    /// receiver is not statically a user-class instance (dynamic dispatch).
    Method(Box<Expr>, String, bool, bool, bool),
    /// `m(…)` inside a class: method of `this` (or static method of the class).
    ThisMethod(ClassIdx, String),
    /// `super.m(…)`: the parent's implementation (static dispatch).
    SuperMethod(ClassIdx, String),
    /// `C.m(…)`: static method resolved by name on a user class.
    Static(ClassIdx, String),
    /// v5 `Class.name(…)` namespace call of a library function.
    Namespace(&'static FnDef),
    /// `class.m(…)`: static method of the class of `this` (or of the class).
    ThisClassStatic(ClassIdx, String),
    /// `o[k](…)`: method lookup by name on objects and instances.
    Index(Box<Expr>, Box<Expr>),
    /// `super(…)`: the parent constructor on `this`.
    SuperCtor(ClassIdx),
    /// `new C(…)` / `C(…)` on a user class.
    New(ClassIdx),
    /// `new Builtin(…)`.
    NewBuiltin(BuiltinClass),
    /// v5 call of overloaded user functions chosen at run time by the classes of the
    /// arguments typed by a union of numbers (LeekScript 6c8fa5b): the first case whose
    /// tested arguments match is called (the first case when none does).
    Overloads(Vec<OverloadCase>),
}

/// The class of a number tested by [`Callee::Overloads`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumKind {
    /// `integer`.
    Int,
    /// `real`.
    Real,
    /// `big_integer`.
    Big,
}

/// A case of [`Callee::Overloads`]: the class tested for each argument (`None`: not
/// tested) and the overload called.
#[derive(Debug, Clone, PartialEq)]
pub struct OverloadCase {
    /// Per argument, the class its value must have.
    pub kinds: Vec<Option<NumKind>>,
    /// The overload.
    pub func: FuncIdx,
}

impl OverloadCase {
    /// Whether the argument values match this case.
    pub fn matches(&self, args: &[Value]) -> bool {
        self.kinds.iter().zip(args).all(|(k, v)| match k {
            None => true,
            Some(NumKind::Int) => matches!(v, Value::Int(_)),
            Some(NumKind::Real) => matches!(v, Value::Real(_)),
            Some(NumKind::Big) => matches!(v, Value::Big(_)),
        })
    }
}

/// The overload of [`Callee::Overloads`] called with `args`.
pub fn pick_overload(cases: &[OverloadCase], args: &[Value]) -> FuncIdx {
    cases
        .iter()
        .find(|c| c.matches(args))
        .or(cases.first())
        .map_or(0, |c| c.func)
}

/// An expression.
#[derive(Debug)]
pub enum Expr {
    /// A constant.
    Const(Value),
    /// A big-integer literal (its creation is charged at run time).
    BigLit(num_bigint::BigInt),
    /// Plain frame slot.
    Local(usize),
    /// Boxed frame slot.
    Boxed(usize),
    /// Captured cell.
    Capture(usize),
    /// Global.
    Global(usize),
    /// `this`.
    This,
    /// A receiver that must not be null (direct field access on a typed receiver).
    Required(Box<Expr>),
    /// `this` as the receiver of `super.x` (a static context has none: fatal cast).
    SuperThis,
    /// Implicit `this.f`.
    ThisField(String),
    /// Static field of a class.
    Static(ClassIdx, String),
    /// A named user function as a value.
    FuncValue(FuncIdx),
    /// A library function as a value.
    SystemValue(&'static str),
    /// A host function as a value.
    HostValue(Rc<HostFn>),
    /// A user class value.
    ClassValue(ClassIdx),
    /// `class` inside a class: the class of `this` in instance code, else the class.
    ThisClass(ClassIdx),
    /// A built-in class value.
    BuiltinClass(BuiltinClass),
    /// Implicit method reference `m` inside a class (bound to `this`, or static).
    MethodValue(ClassIdx, String, bool),
    /// A closure creation.
    Closure(FuncIdx, Vec<CapSrc>),
    /// Array literal.
    Array(Vec<Expr>),
    /// Map literal.
    Map(Vec<(Expr, Expr)>),
    /// Legacy array literal `[e, …]` (v1–3).
    LegacyArray(Vec<Expr>),
    /// Legacy key/value literal `[k : v, …]` (v1–3).
    LegacyMap(Vec<(Expr, Expr)>),
    /// Set literal.
    Set(Vec<SetElem>),
    /// Interval literal.
    Interval {
        /// Lower bound.
        lower: Option<Box<Expr>>,
        /// Upper bound.
        upper: Option<Box<Expr>>,
        /// `[` on the left.
        left_closed: bool,
        /// `]` on the right.
        right_closed: bool,
        /// Kind.
        kind: IntervalKind,
    },
    /// Object literal.
    Object(Vec<(String, Expr)>),
    /// Unary operator.
    Unary(UnOp, Box<Expr>),
    /// Binary operator.
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// `a && b` (operands already wrapped with their charges).
    And(Box<Expr>, Box<Expr>),
    /// `a || b`.
    Or(Box<Expr>, Box<Expr>),
    /// `a ?? b`.
    Coalesce(Box<Expr>, Box<Expr>),
    /// `a ?: b`.
    Elvis(Box<Expr>, Box<Expr>),
    /// `c ? a : b`.
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    /// Post-charge `P(e, n)`: evaluate, then `C(n)`.
    Charge(Box<Expr>, i64),
    /// `place = value`.
    Assign(Box<Place>, Box<Expr>),
    /// `place op= value`.
    Compound(AssignOp, Box<Place>, Box<Expr>),
    /// `place ??= value`.
    CoalesceAssign(Box<Place>, Box<Expr>),
    /// `++` / `--`.
    IncDec {
        /// Target.
        place: Box<Place>,
        /// `++` (else `--`).
        inc: bool,
        /// Prefix form.
        prefix: bool,
    },
    /// A call.
    Call(Callee, Vec<Expr>),
    /// `a[i]` (`?[`), with the cast check of the container's element type.
    Index(Box<Expr>, Box<Expr>, bool, Conv),
    /// `a[s:e:k]`.
    Slice(
        Box<Expr>,
        Option<Box<Expr>>,
        Option<Box<Expr>>,
        Option<Box<Expr>>,
        bool,
    ),
    /// `o.name` / `o?.name`.
    Member(Box<Expr>, String, bool),
    /// Typed conversion of a value (declarations, returns, arguments, literals).
    Cast(Box<Expr>, Conv),
    /// The operand of a bitwise operator or `\` that is not statically a big integer: a big
    /// integer value is read as its low 64 bits (the integer operator applies).
    Low64(Box<Expr>),
    /// `x as T`: [`Expr::Cast`] whose container failures are logged as a cast.
    As(Box<Expr>, Conv),
    /// An argument of a direct call that is not statically of its parameter's container
    /// type: [`Expr::Cast`] (`null` refused) whose failure is logged for parameter `site`.
    ArgCast(Box<Expr>, Conv, u32),
    /// A value stored into a typed container element (v5 refuses null).
    CheckElem(Box<Expr>, Conv),
    /// `x!`.
    NonNull(Box<Expr>, Conv),
    /// The result of calling a value statically typed as a function returning `integer`,
    /// `real` or `boolean` (`Conv::Int/Real/Bool`): unboxed as the reference's generated Java
    /// does (`((Number) r).longValue()`…), failing on another kind (semantics §6.5.3).
    Unbox(Box<Expr>, Conv),
    /// `x == null` shortcut: constant false without evaluating `x`.
    IsNullFalse,
    /// String concatenation of a v5 template.
    Template(Vec<Expr>),
    /// v5 `match`.
    Match(Box<Expr>, Vec<(Option<Vec<Expr>>, Expr)>),
    /// `<<<`: evaluates to the left operand only.
    Left(Box<Expr>),
    /// v1 copy of a value read from a cell (legacy spec §4.2): legacy arrays deeply, sets
    /// one level.
    Copy(Box<Expr>),
    /// v1 copy of a user-function result when the callee returned a cell.
    CopyResult(Box<Expr>),
    /// v1 `x = @y` where `x` is a captured variable and `y` a local of the current frame:
    /// both names now share `x`'s cell (legacy spec §4.2, alias).
    Alias(Box<Place>, usize),
    /// v1 element write on a typed (`Array` / `Map`) variable: a null value is the fatal
    /// `IMPOSSIBLE_CAST(null, type)` (legacy spec §4.6).
    TypedTarget(Box<Expr>, &'static str),
    /// v1 `return <cell>`: the function returns the cell (its caller may copy it).
    CellReturn(Box<Expr>),
    /// v1 `return <call>`: the function returns whatever the callee returned (a cell or
    /// a plain value).
    PassReturn(Box<Expr>),
    /// v1 argument that is a variable or an element: passed with its cell so that an `@`
    /// parameter aliases it.
    RefArg(Box<Place>),
}

/// A `switch` lowering (operations §2.5).
#[derive(Debug)]
pub enum SwitchShape {
    /// Constant dispatch on integer labels; `guarded` when the subject is not statically an
    /// integer.
    Int {
        /// Label value → clause index.
        table: Vec<(i64, usize)>,
        /// Run-time type test.
        guarded: bool,
    },
    /// Constant dispatch on string labels.
    Str {
        /// Label value → clause index.
        table: Vec<(String, usize)>,
        /// Run-time type test.
        guarded: bool,
    },
    /// Comparison chain only.
    Chain,
}

/// One `switch` clause.
#[derive(Debug)]
pub struct SwitchClause {
    /// Case labels (empty for a pure `default` clause).
    pub labels: Vec<Expr>,
    /// Static charge of the comparison test `Σ (1 + cost(label))`.
    pub test_cost: i64,
    /// Whether the clause has a `default` label.
    pub is_default: bool,
    /// Body.
    pub body: Vec<Stmt>,
}

/// A statement.
#[derive(Debug)]
pub enum Stmt {
    /// Position of the next statement: file index and 1-based line (traces, no charge).
    Line(u32, u32),
    /// Expression statement with its post-charge.
    Expr(Expr, i64),
    /// The program's last expression: its value is the result.
    Result(Expr, i64),
    /// Declaration of a local.
    Decl {
        /// Slot.
        slot: usize,
        /// Boxed (captured).
        boxed: bool,
        /// Initialiser.
        init: Option<Expr>,
        /// Conversion to the declared type.
        conv: Conv,
        /// Default value without initialiser.
        default: Value,
        /// Charge after the initialiser (`1 + cost` plain, `cost` boxed).
        cost: i64,
        /// Whether creating the cell is charged (`C(1)`); not for `var y = @x`.
        box_charge: bool,
    },
    /// `global g = e` (first execution only).
    Global {
        /// Global index.
        index: usize,
        /// Initialiser.
        init: Option<Expr>,
        /// Conversion.
        conv: Conv,
        /// Static cost of the initialiser.
        cost: i64,
    },
    /// `return e` (pre-charge).
    Return(Option<Expr>, i64),
    /// `return? e`.
    ReturnOpt(Option<Expr>, i64),
    /// `if` (condition already wrapped with its charge).
    If(Expr, Vec<Stmt>, Vec<Stmt>),
    /// `while`.
    While(Expr, Vec<Stmt>),
    /// `do … while`.
    DoWhile(Vec<Stmt>, Expr),
    /// `for (init; cond; incr)`.
    For {
        /// Initialisation statements.
        init: Vec<Stmt>,
        /// Condition (with charge).
        cond: Expr,
        /// Increment (with charge).
        incr: Expr,
        /// Body.
        body: Vec<Stmt>,
    },
    /// `for (k : v in coll)`.
    ForIn {
        /// Key variable.
        key: Option<Place>,
        /// Value variable.
        value: Place,
        /// Iterated expression (with charge).
        iterable: Expr,
        /// Declaration charge (once).
        decl_cost: i64,
        /// Cells to create for boxed declared loop variables.
        fresh_boxes: Vec<usize>,
        /// Charge per element (1, plus v1 loop-variable cells).
        elem_cost: i64,
        /// Body.
        body: Vec<Stmt>,
    },
    /// `switch`.
    Switch {
        /// Subject.
        subject: Expr,
        /// Static cost of the subject.
        subject_cost: i64,
        /// Clauses in order.
        clauses: Vec<SwitchClause>,
        /// Dispatch shape.
        shape: SwitchShape,
    },
    /// `break` (`C(1)` before).
    Break,
    /// `continue` (`C(1)` before).
    Continue,
    /// A block of statements.
    Block(Vec<Stmt>),
}
