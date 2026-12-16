//! LeekScript analysis (unofficial, clean-room): name resolution, static types and the
//! analysis-level diagnostics of the reference compiler, for language versions 1 to 5
//! (v1–3 differences: `docs/spec/legacy.md` §1.5, §1.6, §6).
//!
//! Source of truth: `docs/spec/syntax.md` §7 (name resolution) and §9 (analysis diagnostics and
//! the static type system).
//!
//! [`analyze`] walks a parsed [`Program`] once, in the reference's order (classes, then
//! functions, then the main block), and produces an [`Analysis`]:
//!
//! * the analysis diagnostics, in emission order (pre-analysis diagnostics first, then
//!   analysis ones), to be appended after the parse diagnostics;
//! * resolution tables keyed by [`NodeId`] (the identity of a syntax-tree node): what every
//!   identifier designates ([`Binding`]), which variable every declaration introduces, the
//!   static type of every expression;
//! * the program's functions (named functions, lambdas, methods… with their frame layout and
//!   captured variables), globals and classes.
//!
//! The tables borrow nothing but are only meaningful for the very [`Program`] value that was
//! analysed (node identities are addresses inside that tree).

use std::collections::HashMap;

use leekscript_host::ManifestIndex;
use leekscript_syntax::ast::{Access, Program};
use leekscript_syntax::{Diagnostic, Parsed};

mod analyzer;
pub mod signatures;
pub mod types;

pub use analyzer::purity::MUTATING;
pub use types::{Cast, ClassId, ClassRef, FnType, Hierarchy, Type};

/// Identity of a syntax-tree node (its address inside the analysed [`Program`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(usize);

impl NodeId {
    /// The identity of `node`, which must live inside the analysed program.
    pub fn of<T>(node: &T) -> NodeId {
        NodeId(std::ptr::from_ref(node) as usize)
    }
}

/// Index of a variable in [`Analysis::vars`].
pub type VarId = usize;
/// Index of a function in [`Analysis::funcs`] (0 is the main block).
pub type FuncId = usize;
/// Index of a global in [`Analysis::globals`].
pub type GlobalId = usize;

/// What a variable is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarKind {
    /// A local declared by `var` / a typed declaration.
    Local,
    /// A function, method or lambda parameter.
    Param,
    /// A `for` / `foreach` loop variable.
    Loop,
}

/// A local variable or parameter.
#[derive(Debug, Clone)]
pub struct VarInfo {
    /// Name.
    pub name: String,
    /// Owning function.
    pub func: FuncId,
    /// Slot in the owning function's frame.
    pub slot: usize,
    /// Kind.
    pub kind: VarKind,
    /// Referenced by an inner function (stored in a shared cell).
    pub captured: bool,
    /// Declared type (`None` when untyped).
    pub declared: Option<Type>,
    /// Static type used by the analysis (declared, or inferred in strict mode, or `any`).
    pub ty: Type,
    /// Number of reads (for `UNUSED_VARIABLE`).
    pub uses: usize,
}

/// The kind of a function-like body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FuncKind {
    /// The main block.
    Main,
    /// A named `function`.
    Named,
    /// An arrow lambda.
    Lambda,
    /// An anonymous `function (…) {…}`.
    Anonymous,
    /// An instance method.
    Method(ClassId),
    /// A static method.
    StaticMethod(ClassId),
    /// A constructor.
    Constructor(ClassId),
}

/// A function-like body: its parameters, frame size and captures.
#[derive(Debug, Clone)]
pub struct FuncInfo {
    /// Kind.
    pub kind: FuncKind,
    /// Name (`""` for lambdas and the main block).
    pub name: String,
    /// Enclosing function (`None` for the main block, named functions and methods).
    pub parent: Option<FuncId>,
    /// Parameters, in order.
    pub params: Vec<VarId>,
    /// Number of frame slots (parameters first).
    pub slots: usize,
    /// Variables of enclosing functions this function reads or writes (directly or through
    /// nested functions), in first-use order.
    pub captures: Vec<VarId>,
    /// Declared return type (`any` when untyped).
    pub ret: Type,
    /// Whether a return type was declared.
    pub ret_declared: bool,
    /// Minimum and maximum argument counts.
    pub min_args: usize,
    /// Maximum argument count.
    pub max_args: usize,
    /// Annotations (`deprecated`, `nodiscard`, `pure`, `unused`, …).
    pub annotations: Vec<String>,
    /// Number of references (for `UNUSED_FUNCTION`).
    pub uses: usize,
}

/// A global variable.
#[derive(Debug, Clone)]
pub struct GlobalInfo {
    /// Name.
    pub name: String,
    /// Declared type.
    pub declared: Option<Type>,
    /// Static type.
    pub ty: Type,
    /// Number of reads.
    pub uses: usize,
}

/// A class field (instance or static).
#[derive(Debug, Clone)]
pub struct FieldInfo {
    /// Name.
    pub name: String,
    /// Declared type.
    pub declared: Option<Type>,
    /// Access level.
    pub access: Access,
    /// `final`.
    pub is_final: bool,
    /// Index of the member in the class declaration.
    pub member: usize,
}

/// A method or constructor.
#[derive(Debug, Clone)]
pub struct MethodInfo {
    /// Name (`constructor` for constructors).
    pub name: String,
    /// Access level.
    pub access: Access,
    /// The body.
    pub func: FuncId,
    /// Minimum argument count.
    pub min: usize,
    /// Maximum argument count.
    pub max: usize,
    /// Index of the member in the class declaration.
    pub member: usize,
}

/// A user class.
#[derive(Debug, Clone)]
pub struct ClassInfo {
    /// Name.
    pub name: String,
    /// User parent class.
    pub parent: Option<ClassId>,
    /// Built-in parent class name (`extends Array` …), if any.
    pub builtin_parent: Option<String>,
    /// Instance fields in declaration order.
    pub fields: Vec<FieldInfo>,
    /// Static fields in declaration order.
    pub static_fields: Vec<FieldInfo>,
    /// Instance methods.
    pub methods: Vec<MethodInfo>,
    /// Static methods.
    pub static_methods: Vec<MethodInfo>,
    /// Constructors.
    pub constructors: Vec<MethodInfo>,
    /// The function context used for field initialisers.
    pub init_func: FuncId,
    /// The function context used for static field initialisers.
    pub static_init_func: FuncId,
    /// v5 enums: the constants (`None` for a class).
    pub enum_info: Option<EnumInfo>,
}

/// The constants of a v5 enum, in declaration order.
#[derive(Debug, Clone, Default)]
pub struct EnumInfo {
    /// Constants: name and value.
    pub constants: Vec<(String, EnumValue)>,
}

impl EnumInfo {
    /// Whether the enum's values are strings.
    pub fn is_string(&self) -> bool {
        matches!(self.constants.first(), Some((_, EnumValue::Str(_))))
    }

    /// The base type of the values (`integer` or `string`).
    pub fn base(&self) -> Type {
        if self.is_string() {
            Type::Str
        } else {
            Type::Int
        }
    }

    /// The value of a constant.
    pub fn value(&self, name: &str) -> Option<&EnumValue> {
        self.constants
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v)
    }
}

/// The value of an enum constant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnumValue {
    /// An integer.
    Int(i64),
    /// A string.
    Str(String),
}

/// What an identifier (or `this`, `class`, `super`) designates.
#[derive(Debug, Clone, PartialEq)]
pub enum Binding {
    /// A local variable or parameter.
    Local(VarId),
    /// A global.
    Global(GlobalId),
    /// A named user function.
    Function(FuncId),
    /// A user class.
    Class(ClassId),
    /// A built-in class.
    BuiltinClass(String),
    /// A system (library) function.
    System(String),
    /// A language constant (`PI`, `SORT_ASC`, …).
    Constant(String),
    /// An instance field of `this` (implicit access inside a method).
    Field(ClassId, String),
    /// A static field of a class (implicit access inside the class).
    StaticField(ClassId, String),
    /// An instance method of `this` (implicit reference inside a method).
    Method(ClassId, String),
    /// A static method of a class (implicit reference inside the class).
    StaticMethod(ClassId, String),
    /// `this`.
    This,
    /// `class` (the current class value).
    ThisClass(ClassId),
    /// `super` (the parent class of the given class).
    Super(ClassId),
    /// Unresolved (a diagnostic was emitted).
    Unknown,
}

/// A literal file path of `fileRead` or of a host function with a file argument, resolved at
/// compile time ([`analyze_with_files`]).
#[derive(Debug, Clone, PartialEq)]
pub enum FileArg {
    /// The file's text: the literal is replaced by it.
    Found(std::rc::Rc<str>),
    /// Over the size limits (`FILE_TOO_LARGE`).
    TooLarge,
}

/// Resolves a literal file path: the offset of the literal in the combined source (its file
/// is the one it is relative to) and the path; `None` when there is no such file
/// (`FILE_NOT_FOUND`).
pub type FileArgResolver<'a> = dyn FnMut(u32, &str) -> Option<FileArg> + 'a;

/// One case of a v5 call dispatched at run time ([`Analysis::overload_dispatch`]): the types
/// tested per argument (`None`: not tested) and the overload called.
pub type OverloadChoice = (Vec<Option<Type>>, FuncId);

/// The result of [`analyze`].
#[derive(Debug, Clone, Default)]
pub struct Analysis {
    /// Analysis diagnostics in emission order (after the parse diagnostics).
    pub diagnostics: Vec<Diagnostic>,
    /// Every local variable and parameter.
    pub vars: Vec<VarInfo>,
    /// Every function-like body; index 0 is the main block.
    pub funcs: Vec<FuncInfo>,
    /// Globals.
    pub globals: Vec<GlobalInfo>,
    /// User classes, in declaration order.
    pub classes: Vec<ClassInfo>,
    /// Identifier resolutions (keyed by the expression node).
    pub bindings: HashMap<NodeId, Binding>,
    /// v5 calls of overloaded user functions chosen at run time (keyed by the callee node):
    /// for each combination of the member types of the arguments whose type is a union of
    /// numbers, the types tested (`None`: argument not tested) and the overload called.
    pub overload_dispatch: HashMap<NodeId, Vec<OverloadChoice>>,
    /// Variables introduced by declarations (keyed by `VarItem`, `Param`, `LambdaParam` or
    /// `ForBinding` nodes).
    pub decls: HashMap<NodeId, VarId>,
    /// Globals introduced by `global` items (keyed by `VarItem` nodes).
    pub global_decls: HashMap<NodeId, GlobalId>,
    /// Function bodies (keyed by `FunctionDecl`, `FunctionExpr`, `LambdaExpr` or `ClassMember`
    /// nodes).
    pub func_nodes: HashMap<NodeId, FuncId>,
    /// Static types of expressions.
    pub types: HashMap<NodeId, Type>,
    /// User classes by name.
    pub class_names: HashMap<String, ClassId>,
    /// Named user functions by name.
    pub function_names: HashMap<String, FuncId>,
    /// Implicit `it` variables of v5 `for e body` loops (keyed by the statement node).
    pub it_vars: HashMap<NodeId, VarId>,
    /// v5 strict mode: incompatible container elements make container casts incompatible.
    pub strict_container_elements: bool,
    /// v5: expressions whose value is known to be a constant of an enum (the enum's class):
    /// enum-typed variables, parameters and returns, constants, `fromValue`/`fromName`.
    pub enum_exprs: HashMap<NodeId, ClassId>,
    /// v2–4 Java name collisions (oracle bcc97d9): field accesses of `this` that read and write
    /// something else (keyed by the `Ident`, `Member` or `Index` expression node).
    pub java_shadow: HashMap<NodeId, JavaShadow>,
    /// v1–3 function names turned into variables by a plain assignment somewhere in the
    /// program (legacy spec §1.5.4): the global holding them and its initial function.
    pub redefined: Vec<(GlobalId, Redefined)>,
    /// Literal file arguments resolved at compile time, by the literal's node: its text.
    pub file_args: HashMap<NodeId, std::rc::Rc<str>>,
}

/// What a v2–4 field access of `this` really reaches (see [`Analysis::java_shadow`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JavaShadow {
    /// The field `u_<n>`: the in-scope local `<n>`.
    Local(VarId),
    /// The field `ai` inside an anonymous function: the AI object.
    Ai,
    /// The field `thiz` inside an anonymous function: null.
    Thiz,
    /// The field `values` inside an anonymous function: reading it fails.
    Values,
}

/// The function a redefined name initially holds (legacy spec §1.5.4).
#[derive(Debug, Clone, PartialEq)]
pub enum Redefined {
    /// A named user function.
    Function(FuncId),
    /// A library or host function.
    System(String),
}

impl Analysis {
    /// Static type of an expression (`any` when unknown).
    pub fn type_of<T>(&self, node: &T) -> Type {
        self.types
            .get(&NodeId::of(node))
            .cloned()
            .unwrap_or(Type::Any)
    }

    /// Binding of an identifier expression.
    pub fn binding<T>(&self, node: &T) -> Option<&Binding> {
        self.bindings.get(&NodeId::of(node))
    }

    /// Variable introduced by a declaration node.
    pub fn decl<T>(&self, node: &T) -> Option<VarId> {
        self.decls.get(&NodeId::of(node)).copied()
    }

    /// Function of a function-like node.
    pub fn func_of<T>(&self, node: &T) -> Option<FuncId> {
        self.func_nodes.get(&NodeId::of(node)).copied()
    }

    /// The chain of a class: the class, its parent, … (most derived first).
    pub fn class_chain(&self, class: ClassId) -> Vec<ClassId> {
        let mut out = vec![class];
        let mut c = class;
        while let Some(p) = self.classes[c].parent {
            if out.contains(&p) {
                break;
            }
            out.push(p);
            c = p;
        }
        out
    }

    /// Whether the analysis produced an error.
    pub fn has_error(&self) -> bool {
        self.diagnostics.iter().any(Diagnostic::is_error)
    }
}

impl Hierarchy for Analysis {
    fn parent(&self, class: ClassId) -> Option<ClassId> {
        self.classes.get(class).and_then(|c| c.parent)
    }
    fn class_name(&self, class: ClassId) -> String {
        self.classes
            .get(class)
            .map_or_else(|| "?".to_string(), |c| c.name.clone())
    }
    fn strict_container_elements(&self) -> bool {
        self.strict_container_elements
    }
}

/// Names of the language constants of a version (`PI`, `SORT_ASC`, …; host constants are not
/// included), in the order of the specification (stdlib §14.2).
pub fn constant_names(version: u32) -> Vec<&'static str> {
    let mut names = analyzer::CONSTANTS.to_vec();
    if version >= 5 {
        names.extend_from_slice(analyzer::V5_CONSTANTS);
    }
    names
}

/// Analyses a parsed file. `source` is the text that was parsed (used for diagnostic
/// parameters quoting source text).
///
/// When parsing stopped on a fatal error the tree is incomplete: the analysis still resolves
/// it (so that tools can inspect it) but its diagnostics should not be reported (spec syntax
/// §9: analysis runs only if parsing finished without a fatal error).
pub fn analyze(parsed: &Parsed, source: &str) -> Analysis {
    analyzer::Analyzer::new(source, parsed.version.number(), parsed.strict).run(&parsed.program)
}

/// Analyses a program directly (version number and strict flag given explicitly).
pub fn analyze_program(program: &Program, source: &str, version: u32, strict: bool) -> Analysis {
    analyzer::Analyzer::new(source, version, strict).run(program)
}

/// Like [`analyze`], with host functions and constants: host names resolve like library
/// ones, calls are checked for arity, argument types and version availability with the
/// library diagnostics, and results take the declared types.
pub fn analyze_with_host(parsed: &Parsed, source: &str, host: &ManifestIndex<'_>) -> Analysis {
    analyzer::Analyzer::new(source, parsed.version.number(), parsed.strict)
        .with_host(host)
        .run(&parsed.program)
}

/// Like [`analyze`] (with host functions and constants when given), with the literal file
/// paths of `fileRead` and of host functions with a file argument resolved through `files`
/// (without it every literal path is `FILE_NOT_FOUND`): their texts are in
/// [`Analysis::file_args`].
pub fn analyze_with_files(
    parsed: &Parsed,
    source: &str,
    host: Option<&ManifestIndex<'_>>,
    files: &mut FileArgResolver<'_>,
) -> Analysis {
    let a =
        analyzer::Analyzer::new(source, parsed.version.number(), parsed.strict).with_files(files);
    match host {
        Some(h) => a.with_host(h),
        None => a,
    }
    .run(&parsed.program)
}

/// Like [`analyze`] (with host functions and constants when given), in flow mode: types are
/// narrowed by more forms than the reference compiler knows, so that code proven safe by a
/// check does not warn. This mode is meant for editors; its diagnostics may differ from the
/// reference compiler's ([`analyze`] keeps them identical).
///
/// Narrowing forms, on top of the reference ones (`x != null`, `x == null` with an early
/// exit, `instanceof`, `mapContainsKey`):
/// - truthiness: `if (x)` (and `!x`, `x && …`) makes a nullable `x` non-null;
/// - `typeOf(x) == TYPE_…` (or `!=`) narrows `x` to the matching union members, the other
///   members when false;
/// - `instanceof` when false removes the class and its subclasses from a union;
/// - v5 type guards (`function f(p) -> p is T`): `f(x)` narrows `x` to `T`;
/// - `a || b` narrows what both sides narrow (types joined);
/// - assignments: after `x = value`, `x` has the members of its declared type the value
///   fits (`N? x` given `new N()` is `N`);
/// - loops: a `while` / `for` condition narrows the body, and holds when false after a loop
///   with no `break`; what a loop assigns is forgotten before it;
/// - join points: after an `if`, a variable keeps a narrowing only when every branch that
///   reaches the end has it (types joined), branches ending in `return`, `break` or
///   `continue` aside.
pub fn analyze_flow(parsed: &Parsed, source: &str, host: Option<&ManifestIndex<'_>>) -> Analysis {
    let a = analyzer::Analyzer::new(source, parsed.version.number(), parsed.strict).with_flow(true);
    match host {
        Some(h) => a.with_host(h),
        None => a,
    }
    .run(&parsed.program)
}
