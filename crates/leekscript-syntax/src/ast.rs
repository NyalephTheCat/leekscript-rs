//! The typed syntax tree. Every node carries a byte [`Span`].
//!
//! The tree mirrors what the reference parser builds (spec §3–§6): statements are kept in source
//! order, declarations stay where they are written (hoisting information is in [`Hoisted`]), and
//! expressions keep the exact shape produced by the reference's operator-insertion algorithm
//! (spec §6.5), including its associativity quirks.

use crate::pragma::Pragma;
use crate::span::Span;

/// A parsed file.
#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    /// Top-level statements, in source order. Truncated at a fatal parse error.
    pub statements: Vec<Stmt>,
    /// Every comment, in source order (for formatters).
    pub comments: Vec<Comment>,
    /// Pragma lines (spec §1.2).
    pub pragmas: Vec<Pragma>,
    /// Declarations registered by the first pass (spec §3.2), in registration order.
    pub hoisted: Hoisted,
    /// The whole source.
    pub span: Span,
}

/// A comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Comment {
    /// Line or block comment.
    pub kind: CommentKind,
    /// Source range, delimiters included (a line comment's span excludes the newline).
    pub span: Span,
}

/// Comment kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentKind {
    /// `// …`
    Line,
    /// `/* … */` (possibly unterminated).
    Block,
}

/// Names pre-registered by the first pass (spec §3.2), in the order they were registered.
///
/// This is what makes functions, classes and globals usable before their declaration; name
/// resolution (another crate) registers them in the order classes → functions → globals (spec
/// §7.2 rule 3).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Hoisted {
    /// User classes (`class Name`).
    pub classes: Vec<Ident>,
    /// User functions (`function name(…)`), with the number of parameters counted by the first
    /// pass.
    pub functions: Vec<HoistedFunction>,
    /// Globals (`global name`).
    pub globals: Vec<Ident>,
}

/// A function registered by the first pass.
#[derive(Debug, Clone, PartialEq)]
pub struct HoistedFunction {
    /// Function name.
    pub name: Ident,
    /// Number of declared parameters.
    pub param_count: usize,
}

/// An identifier occurrence.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Ident {
    /// The identifier text.
    pub name: String,
    /// Its source range.
    pub span: Span,
}

// ---------------------------------------------------------------------------------------------
// Statements
// ---------------------------------------------------------------------------------------------

/// A statement.
#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    /// What kind of statement.
    pub kind: StmtKind,
    /// Source range (including a consumed trailing `;`).
    pub span: Span,
}

/// Statement kinds.
#[derive(Debug, Clone, PartialEq)]
pub enum StmtKind {
    /// `;` met where a statement starts (spec §3.3 rule 3).
    Empty,
    /// Expression statement.
    Expr(Expr),
    /// `var` or typed local declaration (spec §4.2).
    Var(VarDecl),
    /// `global` declaration (spec §4.3).
    Global(GlobalDecl),
    /// `return` (spec §4.7).
    Return(ReturnStmt),
    /// `break`.
    Break,
    /// `continue`.
    Continue,
    /// `if` with its `else if` / `else` chain (spec §4.4).
    If(IfStmt),
    /// `while (c) body`.
    While(WhileStmt),
    /// `do body while (c)`.
    DoWhile(DoWhileStmt),
    /// Classic `for (init; cond; incr)`.
    For(Box<ForStmt>),
    /// `for (v in e)` / `for (k : v in e)`.
    ForIn(Box<ForInStmt>),
    /// v5 `for e body` with the implicit `it` variable.
    ForIt(ForItStmt),
    /// `switch` (spec §4.6).
    Switch(SwitchStmt),
    /// v5 scope block `{ … }` (spec §3.3 rule 5).
    Block(Block),
    /// Function declaration (spec §4.9).
    Function(Box<FunctionDecl>),
    /// Class declaration (spec §4.10).
    Class(Box<ClassDecl>),
    /// `include("path")` (spec §4.11).
    Include(IncludeStmt),
    /// v5 `import …`.
    Import(ImportDecl),
    /// v5 `export …`.
    Export(ExportDecl),
    /// v5 package header `package name`.
    Package(Ident),
    /// v5 package header `depends [test] alias from "dir"`.
    Depends(DependsDecl),
}

/// A braced block.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    /// Statements.
    pub statements: Vec<Stmt>,
    /// Range from `{` to `}`.
    pub span: Span,
}

/// The body of `if` / `else` / loops (spec §3.3 "Blocks").
#[derive(Debug, Clone, PartialEq)]
pub enum Body {
    /// `{ … }`.
    Block(Block),
    /// A brace-less body: exactly one statement.
    Single(Box<Stmt>),
    /// `;`: an empty brace-less body.
    Empty(Span),
}

/// An annotation `@name(args)` (spec §4.12).
#[derive(Debug, Clone, PartialEq)]
pub struct Annotation {
    /// Annotation name (without `@`).
    pub name: Ident,
    /// v5 test-framework arguments.
    pub args: Vec<AnnotationArg>,
    /// Range from `@` to the end of the arguments.
    pub span: Span,
}

/// An annotation argument `[name:] literal`.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationArg {
    /// Optional argument name.
    pub name: Option<Ident>,
    /// The value (a literal when valid).
    pub value: Expr,
}

/// How a local declaration is introduced.
#[derive(Debug, Clone, PartialEq)]
pub enum DeclKind {
    /// `var` (its span).
    Var(Span),
    /// A type.
    Typed(TypeExpr),
}

/// `var a = 1, b` / `integer a = 1`.
#[derive(Debug, Clone, PartialEq)]
pub struct VarDecl {
    /// Annotations before the declaration (v4+).
    pub annotations: Vec<Annotation>,
    /// `var` or the declared type (applies to every item).
    pub kind: DeclKind,
    /// Declared variables.
    pub items: Vec<VarItem>,
}

/// One declared variable.
#[derive(Debug, Clone, PartialEq)]
pub struct VarItem {
    /// Variable name.
    pub name: Ident,
    /// Initialiser.
    pub init: Option<Expr>,
    /// Range of the item.
    pub span: Span,
}

/// `global [Type] a = 1, b`.
#[derive(Debug, Clone, PartialEq)]
pub struct GlobalDecl {
    /// Annotations (v4+).
    pub annotations: Vec<Annotation>,
    /// Declared type.
    pub ty: Option<TypeExpr>,
    /// Declared globals.
    pub items: Vec<VarItem>,
}

/// `return [?] [expr]`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReturnStmt {
    /// `return?`: returns only when the value is truthy (spec §4.7 rule 1).
    pub optional: bool,
    /// The returned value.
    pub value: Option<Expr>,
}

/// `if (cond) body [else …]`.
#[derive(Debug, Clone, PartialEq)]
pub struct IfStmt {
    /// Condition.
    pub cond: Expr,
    /// Then-branch.
    pub then_body: Body,
    /// `else if …` / `else …`.
    pub else_branch: Option<Box<ElseBranch>>,
}

/// An `else` attached to an `if` (spec §4.4 rule 3).
#[derive(Debug, Clone, PartialEq)]
pub struct ElseBranch {
    /// Range from `else` to the end of the branch.
    pub span: Span,
    /// The branch.
    pub kind: ElseKind,
}

/// `else if` or plain `else`.
#[derive(Debug, Clone, PartialEq)]
pub enum ElseKind {
    /// `else if (c) body …`.
    If(IfStmt),
    /// `else body`.
    Else(Body),
}

/// `while (cond) body`.
#[derive(Debug, Clone, PartialEq)]
pub struct WhileStmt {
    /// Condition.
    pub cond: Expr,
    /// Body.
    pub body: Body,
}

/// `do body while (cond)`.
#[derive(Debug, Clone, PartialEq)]
pub struct DoWhileStmt {
    /// Body.
    pub body: Body,
    /// Condition.
    pub cond: Expr,
}

/// Declaration part of a `for` variable.
#[derive(Debug, Clone, PartialEq)]
pub enum ForDecl {
    /// No declaration: the loop assigns an existing variable (spec §4.5 rule 3.9).
    None,
    /// `var`.
    Var(Span),
    /// A type.
    Typed(TypeExpr),
}

/// A `for` loop variable: `[var|Type] [@] name`.
#[derive(Debug, Clone, PartialEq)]
pub struct ForBinding {
    /// Declaration.
    pub decl: ForDecl,
    /// Span of an `@` reference marker (v1: by-reference binding; v2+: deprecated no-op).
    pub reference: Option<Span>,
    /// Variable name.
    pub name: Ident,
}

/// `for (binding = init; cond; incr) body`.
#[derive(Debug, Clone, PartialEq)]
pub struct ForStmt {
    /// Loop variable.
    pub binding: ForBinding,
    /// Initial value.
    pub init: Expr,
    /// Condition.
    pub cond: Expr,
    /// Increment.
    pub incr: Expr,
    /// Body.
    pub body: Body,
}

/// `for ([key :] value in iterable) body`.
#[derive(Debug, Clone, PartialEq)]
pub struct ForInStmt {
    /// Key variable (`for (k : v in …)`).
    pub key: Option<ForBinding>,
    /// Value variable.
    pub value: ForBinding,
    /// Iterated expression.
    pub iterable: Expr,
    /// Body.
    pub body: Body,
}

/// v5 `for iterable body` with the implicit variable `it` (located on the `for` keyword).
#[derive(Debug, Clone, PartialEq)]
pub struct ForItStmt {
    /// Span of the `for` keyword (location of the implicit `it`).
    pub for_span: Span,
    /// Iterated expression.
    pub iterable: Expr,
    /// Body.
    pub body: Body,
}

/// `switch (subject) { clauses }`.
#[derive(Debug, Clone, PartialEq)]
pub struct SwitchStmt {
    /// Switched value.
    pub subject: Expr,
    /// Clauses in order.
    pub clauses: Vec<SwitchClause>,
}

/// One or more labels followed by statements.
#[derive(Debug, Clone, PartialEq)]
pub struct SwitchClause {
    /// `case v:` / `default:` labels.
    pub labels: Vec<SwitchLabel>,
    /// Statements of the clause.
    pub body: Vec<Stmt>,
    /// Range of the clause.
    pub span: Span,
}

/// A switch label.
#[derive(Debug, Clone, PartialEq)]
pub enum SwitchLabel {
    /// `case expr:`.
    Case(Expr),
    /// `default:` (span of the keyword).
    Default(Span),
}

/// A parameter of a function, method, constructor or anonymous function.
#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    /// Declared type.
    pub ty: Option<TypeExpr>,
    /// Span of an `@` reference marker (v1: by-reference binding; v2+: deprecated no-op).
    pub reference: Option<Span>,
    /// Parameter name (for an invalid name, the offending token's text).
    pub name: Ident,
    /// Default value.
    pub default: Option<Expr>,
    /// Range of the parameter.
    pub span: Span,
}

/// Return specification after `->` / `=>`.
#[derive(Debug, Clone, PartialEq)]
pub enum ReturnSpec {
    /// A return type.
    Type(TypeExpr),
    /// v5 type guard `-> p is T` (the function returns `boolean`).
    Guard {
        /// Guarded parameter.
        param: Ident,
        /// Guarded type.
        ty: TypeExpr,
    },
}

/// `function name<T>(params) -> R { body }`.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionDecl {
    /// Annotations (v4+).
    pub annotations: Vec<Annotation>,
    /// Function name.
    pub name: Ident,
    /// v5 type parameters.
    pub type_params: Vec<Ident>,
    /// Parameters.
    pub params: Vec<Param>,
    /// Return type / guard.
    pub ret: Option<ReturnSpec>,
    /// Body.
    pub body: Block,
}

/// Member access level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// `public` (the default).
    Public,
    /// `protected`.
    Protected,
    /// `private`.
    Private,
}

/// `class Name<T> extends Parent { members }`.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassDecl {
    /// Annotations (v4+).
    pub annotations: Vec<Annotation>,
    /// Class name.
    pub name: Ident,
    /// v5 type parameters.
    pub type_params: Vec<Ident>,
    /// Parent class name.
    pub extends: Option<Ident>,
    /// Members in order.
    pub members: Vec<ClassMember>,
    /// v5 `enum Name { A, B = 2 … }`: the constants (`None` for a class).
    pub enum_constants: Option<Vec<EnumConstant>>,
    /// lsx `interface Name`: a bodiless method (its body's span is empty) is required, a
    /// method with a body is a default.
    pub interface: bool,
    /// lsx `class C implements I, J` / `interface I extends J, K`.
    pub implements: Vec<Ident>,
}

impl ClassDecl {
    /// Whether this is a v5 enum declaration.
    pub fn is_enum(&self) -> bool {
        self.enum_constants.is_some()
    }
}

/// A constant of a v5 enum: `NAME` or `NAME = value`.
#[derive(Debug, Clone, PartialEq)]
pub struct EnumConstant {
    /// Constant name.
    pub name: Ident,
    /// Written value (an integer or string literal; checked by the analysis).
    pub value: Option<Expr>,
    /// lsx payload variant `Circle(r)`: its fields.
    pub fields: Option<Vec<Ident>>,
    /// Range of the constant.
    pub span: Span,
}

/// A class member.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassMember {
    /// Annotations (v4+).
    pub annotations: Vec<Annotation>,
    /// Access level and the span of its keyword (`None` = default public).
    pub access: Option<(Access, Span)>,
    /// Span of `static`.
    pub static_span: Option<Span>,
    /// Span of `final`.
    pub final_span: Option<Span>,
    /// Field, method or constructor.
    pub kind: MemberKind,
    /// Range of the member.
    pub span: Span,
}

/// Member kinds.
#[derive(Debug, Clone, PartialEq)]
pub enum MemberKind {
    /// A field.
    Field {
        /// Declared type.
        ty: Option<TypeExpr>,
        /// Field name.
        name: Ident,
        /// Initialiser.
        init: Option<Expr>,
    },
    /// A method.
    Method {
        /// Prefix return type.
        ret: Option<TypeExpr>,
        /// Method name.
        name: Ident,
        /// Parameters.
        params: Vec<Param>,
        /// v5 type guard `-> p is T`.
        guard: Option<(Ident, TypeExpr)>,
        /// Body.
        body: Block,
    },
    /// `constructor(params) { body }`.
    Constructor {
        /// Parameters.
        params: Vec<Param>,
        /// Body.
        body: Block,
    },
}

/// `include("path")`.
#[derive(Debug, Clone, PartialEq)]
pub struct IncludeStmt {
    /// The path literal.
    pub path: StringLit,
    /// Span of the path token.
    pub path_span: Span,
}

/// v5 `import { a, b as c } from "path"` / `import * as Ns from "path"`.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportDecl {
    /// Imported names.
    pub kind: ImportKind,
    /// Module path.
    pub path: StringLit,
    /// Span of the path token.
    pub path_span: Span,
}

/// What an import binds.
#[derive(Debug, Clone, PartialEq)]
pub enum ImportKind {
    /// `{ a, b as c }`: (imported name, local alias).
    Named(Vec<(Ident, Option<Ident>)>),
    /// `* as Ns`.
    Namespace(Ident),
}

/// v5 `export …`.
#[derive(Debug, Clone, PartialEq)]
pub enum ExportDecl {
    /// `export` before a declaration (function, class, global, var, typed variable).
    Decl(Box<Stmt>),
    /// `export { a, b } from "path"`.
    From {
        /// Re-exported names.
        names: Vec<Ident>,
        /// Module path.
        path: StringLit,
        /// Span of the path token.
        path_span: Span,
    },
}

/// v5 `depends [test] alias from "dir"`.
#[derive(Debug, Clone, PartialEq)]
pub struct DependsDecl {
    /// `depends test …`.
    pub test: bool,
    /// Alias.
    pub alias: Ident,
    /// Directory literal.
    pub path: StringLit,
}

// ---------------------------------------------------------------------------------------------
// Expressions
// ---------------------------------------------------------------------------------------------

/// An expression.
#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    /// What kind of expression.
    pub kind: ExprKind,
    /// Source range.
    pub span: Span,
}

/// Expression kinds.
#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    /// Placeholder for an expression that failed to parse (a diagnostic was emitted).
    Error,
    /// Number literal (`∞` and `π` included).
    Number(NumberLit),
    /// String literal.
    String(StringLit),
    /// v5 interpolated string `"a${x}b"`.
    Template(Vec<TemplatePart>),
    /// `true` / `false`.
    Bool(bool),
    /// `null`.
    Null,
    /// Variable reference.
    Ident(String),
    /// `this`.
    This,
    /// `class` (the current class value).
    Class,
    /// `super`.
    Super,
    /// `[a, b]` (v4+: Array; v1–3: legacy array).
    Array(Vec<Expr>),
    /// `[k: v]` and `[:]` (v4+: Map; v1–3: legacy array).
    Map(Vec<MapEntry>),
    /// `<a, b, 1..3>`.
    Set(Vec<SetItem>),
    /// `[a..b]`, `]a..b[`, …
    Interval(IntervalLit),
    /// `{a: 1}` (v2+).
    Object(Vec<ObjectField>),
    /// `(e)`.
    Paren(Box<Expr>),
    /// Prefix operator.
    Unary {
        /// Operator.
        op: UnaryOp,
        /// Span of the operator token.
        op_span: Span,
        /// Operand.
        operand: Box<Expr>,
    },
    /// Postfix `++`, `--`, `!`.
    Postfix {
        /// Operator.
        op: PostfixOp,
        /// Span of the operator token.
        op_span: Span,
        /// Operand.
        operand: Box<Expr>,
    },
    /// Binary operator, including assignments.
    Binary {
        /// Operator.
        op: BinaryOp,
        /// Span of the operator token(s).
        op_span: Span,
        /// Left operand.
        left: Box<Expr>,
        /// Right operand.
        right: Box<Expr>,
    },
    /// `cond ? then : else`.
    Ternary {
        /// Condition.
        cond: Box<Expr>,
        /// Then-branch.
        then: Box<Expr>,
        /// Else-branch.
        otherwise: Box<Expr>,
    },
    /// `e as T`.
    Cast {
        /// Converted expression.
        expr: Box<Expr>,
        /// Target type.
        ty: TypeExpr,
    },
    /// `f(args)`.
    Call {
        /// Callee.
        callee: Box<Expr>,
        /// Arguments.
        args: Vec<Expr>,
    },
    /// `a[i]` / `a?[i]`.
    Index {
        /// Indexed expression.
        target: Box<Expr>,
        /// Index.
        index: Box<Expr>,
        /// `?[`.
        optional: bool,
    },
    /// `a[s:e:k]` (v4+).
    Slice {
        /// Sliced expression.
        target: Box<Expr>,
        /// Start.
        start: Option<Box<Expr>>,
        /// End.
        end: Option<Box<Expr>>,
        /// Step.
        step: Option<Box<Expr>>,
        /// Whether a second `:` was written.
        step_colon: bool,
        /// `?[`.
        optional: bool,
    },
    /// `a.b` / `a?.b`.
    Member {
        /// Receiver.
        object: Box<Expr>,
        /// Member name (`class` and `super` allowed).
        name: Ident,
        /// `?.`.
        optional: bool,
    },
    /// `function (params) { … }`.
    Function(Box<FunctionExpr>),
    /// Arrow lambda.
    Lambda(Box<LambdaExpr>),
    /// v5 `match (e) { … }`.
    Match(Box<MatchExpr>),
}

/// A number literal.
#[derive(Debug, Clone, PartialEq)]
pub struct NumberLit {
    /// Token text (`∞`, `π` for the special tokens).
    pub raw: String,
    /// Whether a unary minus was folded into the literal (spec §6.4 rule 3).
    pub negative: bool,
    /// The value (integer 0 for an invalid number).
    pub value: NumberValue,
}

/// The value of a number literal.
#[derive(Debug, Clone, PartialEq)]
pub enum NumberValue {
    /// `integer`.
    Integer(i64),
    /// `real`.
    Real(f64),
    /// `big_integer` (`L` suffix), as a decimal string with an optional `-`.
    BigInteger(String),
}

/// A string literal.
#[derive(Debug, Clone, PartialEq)]
pub struct StringLit {
    /// Raw token text, quotes included.
    pub raw: String,
    /// Decoded value (spec §2.6).
    pub value: String,
}

/// A part of a v5 interpolated string.
#[derive(Debug, Clone, PartialEq)]
pub enum TemplatePart {
    /// A literal chunk.
    Text(StringLit, Span),
    /// An embedded expression.
    Expr(Expr),
}

/// `key: value` in a map literal.
#[derive(Debug, Clone, PartialEq)]
pub struct MapEntry {
    /// Key.
    pub key: Expr,
    /// Value.
    pub value: Expr,
}

/// An element of a set literal.
#[derive(Debug, Clone, PartialEq)]
pub enum SetItem {
    /// A value.
    Value(Expr),
    /// An integer range `a..b`.
    Range(Expr, Expr),
}

/// An interval literal.
#[derive(Debug, Clone, PartialEq)]
pub struct IntervalLit {
    /// Lower bound (`None` = −∞).
    pub lower: Option<Box<Expr>>,
    /// Upper bound (`None` = +∞).
    pub upper: Option<Box<Expr>>,
    /// Lower end closed (`[`).
    pub lower_closed: bool,
    /// Upper end closed (`]`).
    pub upper_closed: bool,
}

/// `key: value` in an object literal.
#[derive(Debug, Clone, PartialEq)]
pub struct ObjectField {
    /// Key.
    pub key: Ident,
    /// Value.
    pub value: Expr,
}

/// `function (params) -> R { body }`.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionExpr {
    /// Parameters.
    pub params: Vec<Param>,
    /// Return type.
    pub ret: Option<TypeExpr>,
    /// Body.
    pub body: Block,
}

/// A lambda parameter.
#[derive(Debug, Clone, PartialEq)]
pub struct LambdaParam {
    /// Declared type.
    pub ty: Option<TypeExpr>,
    /// Name.
    pub name: Ident,
}

/// An arrow lambda (spec §6.8).
#[derive(Debug, Clone, PartialEq)]
pub struct LambdaExpr {
    /// Parameters.
    pub params: Vec<LambdaParam>,
    /// Return type written after the arrow (spec §6.8 rule 5).
    pub ret: Option<TypeExpr>,
    /// Body.
    pub body: LambdaBody,
}

/// Lambda body.
#[derive(Debug, Clone, PartialEq)]
pub enum LambdaBody {
    /// A single expression, returned.
    Expr(Box<Expr>),
    /// `{ statements }`.
    Block(Block),
}

/// v5 `match (subject) { arms }`.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchExpr {
    /// Matched value.
    pub subject: Expr,
    /// Arms.
    pub arms: Vec<MatchArm>,
}

/// `patterns -> value`.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchArm {
    /// Patterns (`None` = `_` default arm).
    pub patterns: Option<Vec<Expr>>,
    /// Value.
    pub value: Expr,
    /// Range of the arm.
    pub span: Span,
}

/// Prefix operators (spec §6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    /// `-`
    Neg,
    /// `!`
    Not,
    /// `not`
    NotKeyword,
    /// `~`
    BitNot,
    /// `++` (prefix)
    PreInc,
    /// `--` (prefix)
    PreDec,
    /// `@` (v1: reference / no-copy marker; v2+: no-op, deprecated)
    Ref,
    /// `new`
    New,
}

/// Postfix operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostfixOp {
    /// `++`
    Inc,
    /// `--`
    Dec,
    /// `!` (non-null assertion)
    NonNull,
}

/// Binary operators (spec §6.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum BinaryOp {
    Mul,
    /// `/` (real division)
    Div,
    /// `\` (integer division)
    IntDiv,
    Mod,
    /// `**`
    Pow,
    Add,
    Sub,
    Shl,
    Shr,
    /// `>>>`
    UShr,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    /// `===`
    StrictEq,
    /// `!==`
    StrictNe,
    /// `is` (same as `==`, spec §6.6 rule 4)
    Is,
    /// `is not` (same as `!=`)
    IsNot,
    Instanceof,
    In,
    NotIn,
    BitAnd,
    BitXor,
    BitOr,
    /// `&&` / `and`
    And,
    /// `||` / `or`
    Or,
    Xor,
    /// `??`
    Coalesce,
    /// `?:` (v4+)
    Elvis,
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    IntDivAssign,
    ModAssign,
    PowAssign,
    ShlAssign,
    ShrAssign,
    UShrAssign,
    BitAndAssign,
    BitOrAssign,
    /// `^=` (xor-assignment in v2+, power-assignment in v1)
    BitXorAssign,
    CoalesceAssign,
    /// `<<<`: lexed but mapped to no operator. No longer produced: the parser drops such
    /// operator tokens (`a <<< + b` is `a + b`, oracle); kept for API compatibility.
    UnmappedShl3,
    /// `<<<=`: like [`BinaryOp::UnmappedShl3`] (no longer produced).
    UnmappedShl3Assign,
}

impl BinaryOp {
    /// `true` for `=` and every compound assignment.
    pub fn is_assignment(self) -> bool {
        use BinaryOp::*;
        matches!(
            self,
            Assign
                | AddAssign
                | SubAssign
                | MulAssign
                | DivAssign
                | IntDivAssign
                | ModAssign
                | PowAssign
                | ShlAssign
                | ShrAssign
                | UShrAssign
                | BitAndAssign
                | BitOrAssign
                | BitXorAssign
                | CoalesceAssign
                | UnmappedShl3Assign
        )
    }
}

// ---------------------------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------------------------

/// A type annotation (spec §5).
#[derive(Debug, Clone, PartialEq)]
pub struct TypeExpr {
    /// What kind of type.
    pub kind: TypeKind,
    /// Source range.
    pub span: Span,
}

/// Type annotation kinds.
#[derive(Debug, Clone, PartialEq)]
pub enum TypeKind {
    /// A named type without arguments: `void boolean any integer real string big_integer Class
    /// Object`, a class name or a v5 type variable.
    Named(String),
    /// `null`.
    Null,
    /// `Array` / `Array<T>`.
    Array(Option<Box<TypeExpr>>),
    /// `Set` / `Set<T>`.
    Set(Option<Box<TypeExpr>>),
    /// `Map` / `Map<K, V>`.
    Map(Option<(Box<TypeExpr>, Box<TypeExpr>)>),
    /// `Function` / `Function<A, B => R>`.
    Function {
        /// Whether `<…>` was written.
        explicit: bool,
        /// Parameter types.
        params: Vec<TypeExpr>,
        /// Return type.
        ret: Option<Box<TypeExpr>>,
    },
    /// v5 generic class instance `Box<integer>`.
    Generic {
        /// Class name.
        name: String,
        /// Type arguments.
        args: Vec<TypeExpr>,
    },
    /// `T?` (= `T | null`).
    Nullable(Box<TypeExpr>),
    /// `A | B | …`.
    Union(Vec<TypeExpr>),
}
