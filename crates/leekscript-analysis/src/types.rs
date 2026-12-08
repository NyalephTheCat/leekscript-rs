//! The static type system (spec syntax §9.7–§9.9): types, the `accepts` compatibility lattice
//! and operator result types.

use std::fmt;

/// Index of a user class in [`crate::Analysis::classes`].
pub type ClassId = usize;

/// A built-in class usable as a value or a type (spec syntax §7.7).
pub const BUILTIN_CLASSES: &[&str] = &[
    "Value",
    "Null",
    "Boolean",
    "Integer",
    "Real",
    "BigInteger",
    "Number",
    "Array",
    "Interval",
    "Set",
    "String",
    "Object",
    "Function",
    "JSON",
    "System",
    "Class",
    "Map",
    "Math",
];

/// `true` when `name` is a built-in class in this version (spec syntax §7.7 rule 1).
pub fn is_builtin_class(name: &str, version: u32) -> bool {
    // Legacy spec §5.9.1: no built-in class name in v1, only `Class` in v2.
    if version < 2 || (version == 2 && name != "Class") {
        return false;
    }
    match name {
        "Map" => version >= 4,
        "Math" => version >= 5,
        _ => BUILTIN_CLASSES.contains(&name),
    }
}

/// A class referenced by a type: a user class or a built-in one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ClassRef {
    /// A user class.
    User(ClassId),
    /// A built-in class (its name).
    Builtin(&'static str),
}

/// A function type.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FnType {
    /// Parameter types.
    pub params: Vec<Type>,
    /// Minimum number of arguments.
    pub min: usize,
    /// Maximum number of arguments.
    pub max: usize,
    /// Return type.
    pub ret: Type,
}

/// A static type.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Type {
    /// `any` (dynamically typed).
    Any,
    /// `void` (no value).
    Void,
    /// `null`.
    Null,
    /// `boolean`.
    Bool,
    /// `integer`.
    Int,
    /// `real`.
    Real,
    /// `big_integer`.
    Big,
    /// `string`.
    Str,
    /// Element type of an empty literal (`Array<empty>`).
    Empty,
    /// `Array<T>`.
    Array(Box<Type>),
    /// `Map<K, V>`.
    Map(Box<Type>, Box<Type>),
    /// `Set<T>`.
    Set(Box<Type>),
    /// `Interval<T>`.
    Interval(Box<Type>),
    /// `Object` (anonymous objects).
    Object,
    /// A function type.
    Function(Box<FnType>),
    /// A class value (`Class<A>`, or `Class` when unknown).
    ClassValue(Option<ClassRef>),
    /// An instance of a user class.
    Instance(ClassId),
    /// A union of at least two members.
    Union(Vec<Type>),
    /// Member lookup sentinel: the member certainly does not exist.
    Error,
    /// Member lookup sentinel: the member may not exist.
    Warning,
}

/// Result of [`Type::accepts`], ordered from best to worst (spec syntax §9.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cast {
    /// Same type.
    Equals,
    /// Widening.
    Upcast,
    /// Narrowing that cannot fail (real → integer).
    SafeDowncast,
    /// Narrowing that may fail at run time.
    UnsafeDowncast,
    /// Never compatible.
    Incompatible,
}

/// The class hierarchy, needed to compare instance types.
pub trait Hierarchy {
    /// The parent of a user class.
    fn parent(&self, class: ClassId) -> Option<ClassId>;
    /// The name of a user class (for display).
    fn class_name(&self, class: ClassId) -> String;
    /// v5 strict `STRICT_CONTAINER_ELEMENTS`: incompatible container elements make the
    /// container cast incompatible.
    fn strict_container_elements(&self) -> bool {
        false
    }
}

/// A hierarchy without classes.
pub struct NoClasses;

impl Hierarchy for NoClasses {
    fn parent(&self, _class: ClassId) -> Option<ClassId> {
        None
    }
    fn class_name(&self, class: ClassId) -> String {
        format!("#{class}")
    }
}

fn is_subclass(h: &dyn Hierarchy, mut c: ClassId, of: ClassId) -> bool {
    let mut guard = 0;
    loop {
        if c == of {
            return true;
        }
        guard += 1;
        match h.parent(c) {
            Some(p) if guard < 64 => c = p,
            _ => return false,
        }
    }
}

impl Type {
    /// `T | null`.
    pub fn nullable(self) -> Type {
        Type::union(vec![self, Type::Null])
    }

    /// `Array<any>`.
    pub fn any_array() -> Type {
        Type::Array(Box::new(Type::Any))
    }

    /// `Map<any, any>`.
    pub fn any_map() -> Type {
        Type::Map(Box::new(Type::Any), Box::new(Type::Any))
    }

    /// The plain `Function` type.
    pub fn any_function() -> Type {
        Type::Function(Box::new(FnType {
            params: Vec::new(),
            min: 0,
            max: 0,
            ret: Type::Any,
        }))
    }

    /// Builds a normalised union (flattened, without duplicates; a single member is returned
    /// as is; `any` absorbs everything).
    pub fn union(members: Vec<Type>) -> Type {
        let mut out: Vec<Type> = Vec::new();
        for m in members {
            match m {
                Type::Union(ms) => {
                    for x in ms {
                        if !out.contains(&x) {
                            out.push(x);
                        }
                    }
                }
                Type::Void => {}
                x => {
                    if !out.contains(&x) {
                        out.push(x);
                    }
                }
            }
        }
        if out.contains(&Type::Any) {
            return Type::Any;
        }
        match out.len() {
            0 => Type::Void,
            1 => out.pop().unwrap_or(Type::Any),
            _ => Type::Union(out),
        }
    }

    /// Members of a union, or the type itself.
    pub fn members(&self) -> Vec<Type> {
        match self {
            Type::Union(ms) => ms.clone(),
            t => vec![t.clone()],
        }
    }

    /// `true` for `any`.
    pub fn is_any(&self) -> bool {
        matches!(self, Type::Any)
    }

    /// Whether `null` is a possible value.
    pub fn can_be_null(&self) -> bool {
        match self {
            Type::Any | Type::Null => true,
            Type::Union(ms) => ms.iter().any(Type::can_be_null),
            _ => false,
        }
    }

    /// The type without `null`.
    pub fn without_null(&self) -> Type {
        match self {
            Type::Union(ms) => {
                Type::union(ms.iter().filter(|m| **m != Type::Null).cloned().collect())
            }
            Type::Null => Type::Void,
            t => t.clone(),
        }
    }

    /// `integer` or `real`.
    pub fn is_primitive_number(&self) -> bool {
        matches!(self, Type::Int | Type::Real)
    }

    /// Integer, real or big integer.
    pub fn is_number(&self) -> bool {
        matches!(self, Type::Int | Type::Real | Type::Big)
    }

    /// `target.accepts(source)` (spec syntax §9.8).
    pub fn accepts(&self, src: &Type, h: &dyn Hierarchy) -> Cast {
        if self == src {
            return Cast::Equals;
        }
        if self.is_any() {
            return Cast::Upcast;
        }
        if src.is_any() {
            return Cast::UnsafeDowncast;
        }
        if let Type::Union(targets) = self {
            let best_of = |s: &Type| {
                targets
                    .iter()
                    .map(|t| t.accepts(s, h))
                    .min()
                    .unwrap_or(Cast::Incompatible)
            };
            return match src {
                Type::Union(sources) => {
                    let casts: Vec<Cast> = sources.iter().map(best_of).collect();
                    let worst = casts.iter().copied().max().unwrap_or(Cast::Equals);
                    if worst == Cast::Incompatible && casts.iter().any(|c| *c != Cast::Incompatible)
                    {
                        Cast::UnsafeDowncast
                    } else if worst == Cast::Equals {
                        Cast::Upcast
                    } else {
                        worst
                    }
                }
                s => {
                    let best = best_of(s);
                    if best == Cast::Equals {
                        Cast::Upcast
                    } else {
                        best
                    }
                }
            };
        }
        if let Type::Union(sources) = src {
            let casts: Vec<Cast> = sources.iter().map(|s| self.accepts(s, h)).collect();
            let incompatible = casts.contains(&Cast::Incompatible);
            let compatible = casts.iter().any(|c| *c != Cast::Incompatible);
            if incompatible && compatible {
                return Cast::UnsafeDowncast;
            }
            return casts.into_iter().max().unwrap_or(Cast::Equals);
        }
        let strict_elements = h.strict_container_elements();
        let cap = |c: Cast| {
            if c == Cast::Incompatible && strict_elements {
                Cast::Incompatible
            } else if c >= Cast::SafeDowncast {
                Cast::UnsafeDowncast
            } else if c == Cast::Equals {
                Cast::Upcast
            } else {
                c
            }
        };
        match (self, src) {
            (Type::Real, Type::Int) => Cast::Upcast,
            (Type::Int, Type::Real) => Cast::SafeDowncast,
            (Type::Int, Type::Big) => Cast::SafeDowncast,
            (Type::Big, Type::Int) => Cast::Upcast,
            (Type::Real, Type::Big) | (Type::Big, Type::Real) => Cast::SafeDowncast,
            (Type::Array(t), Type::Array(s)) | (Type::Set(t), Type::Set(s)) => {
                if **s == Type::Empty || **t == Type::Empty {
                    Cast::Upcast
                } else {
                    cap(t.accepts(s, h))
                }
            }
            (Type::Interval(t), Type::Interval(s)) => {
                if **s == Type::Empty || **t == Type::Empty {
                    Cast::Upcast
                } else {
                    cap(t.accepts(s, h))
                }
            }
            (Type::Map(tk, tv), Type::Map(sk, sv)) => {
                if **sk == Type::Empty {
                    Cast::Upcast
                } else {
                    cap(tk.accepts(sk, h).max(tv.accepts(sv, h)))
                }
            }
            (Type::Instance(t), Type::Instance(s)) => {
                if is_subclass(h, *s, *t) {
                    Cast::Upcast
                } else if is_subclass(h, *t, *s) {
                    Cast::UnsafeDowncast
                } else {
                    Cast::Incompatible
                }
            }
            (Type::ClassValue(None), Type::ClassValue(_)) => Cast::Upcast,
            (Type::ClassValue(_), Type::ClassValue(_)) => Cast::Upcast,
            (Type::Function(t), Type::Function(s)) => {
                if s.params.len() < t.min && s.max < t.min {
                    return Cast::Incompatible;
                }
                let mut worst = t.ret.accepts(&s.ret, h);
                if t.ret == Type::Any || t.ret == Type::Void {
                    worst = Cast::Upcast;
                }
                for (tp, sp) in t.params.iter().zip(&s.params) {
                    worst = worst.max(sp.accepts(tp, h));
                }
                if worst == Cast::Equals {
                    Cast::Upcast
                } else {
                    worst
                }
            }
            _ => Cast::Incompatible,
        }
    }

    /// `true` when values of this type can be iterated by `for … in`.
    pub fn iterable(&self) -> Option<bool> {
        match self {
            Type::Any => None,
            Type::Array(_) | Type::Map(..) | Type::Set(_) | Type::Interval(_) => Some(true),
            Type::Union(ms) => {
                let r: Vec<Option<bool>> = ms.iter().map(Type::iterable).collect();
                if r.iter().all(|x| *x == Some(true)) {
                    Some(true)
                } else if r.iter().all(|x| *x == Some(false)) {
                    Some(false)
                } else {
                    None
                }
            }
            _ => Some(false),
        }
    }

    /// Display form used in diagnostic parameters (spec syntax §9.7).
    pub fn display(&self, h: &dyn Hierarchy) -> String {
        match self {
            Type::Any => "any".into(),
            Type::Void => "void".into(),
            Type::Null => "null".into(),
            Type::Bool => "boolean".into(),
            Type::Int => "integer".into(),
            Type::Real => "real".into(),
            Type::Big => "big_integer".into(),
            Type::Str => "string".into(),
            Type::Empty => "empty".into(),
            Type::Array(e) => match **e {
                Type::Any => "Array".into(),
                ref e => format!("Array<{}>", e.display(h)),
            },
            Type::Set(e) => match **e {
                Type::Any => "Set".into(),
                ref e => format!("Set<{}>", e.display(h)),
            },
            Type::Interval(e) => match **e {
                Type::Any => "Interval".into(),
                ref e => format!("Interval<{}>", e.display(h)),
            },
            Type::Map(k, v) => {
                if **k == Type::Any && **v == Type::Any {
                    "Map".into()
                } else if **k == Type::Empty && **v == Type::Empty {
                    // Oracle: the empty map literal's type.
                    "Map<empty>".into()
                } else {
                    format!("Map<{}, {}>", k.display(h), v.display(h))
                }
            }
            Type::Object => "Object".into(),
            Type::Function(f) => {
                if f.params.is_empty() && f.ret == Type::Any {
                    "Function".into()
                } else {
                    let ps: Vec<String> = f.params.iter().map(|p| p.display(h)).collect();
                    format!("Function<{} => {}>", ps.join(", "), f.ret.display(h))
                }
            }
            Type::ClassValue(None) => "Class".into(),
            Type::ClassValue(Some(ClassRef::User(c))) => format!("Class<{}>", h.class_name(*c)),
            Type::ClassValue(Some(ClassRef::Builtin(n))) => format!("Class<{n}>"),
            Type::Instance(c) => h.class_name(*c),
            Type::Union(ms) => {
                if ms.len() == 2 && ms.contains(&Type::Null) {
                    let other = ms.iter().find(|m| **m != Type::Null).unwrap_or(&Type::Any);
                    format!("{}?", other.display(h))
                } else {
                    let ps: Vec<String> = ms.iter().map(|m| m.display(h)).collect();
                    ps.join(" | ")
                }
            }
            Type::Error => "error".into(),
            Type::Warning => "warning".into(),
        }
    }

    /// Whether every member is one of `integer`, `boolean`, `null`.
    fn all_in(&self, f: &dyn Fn(&Type) -> bool) -> bool {
        self.members().iter().all(f)
    }

    /// Whether some member satisfies `f`.
    fn any_member(&self, f: &dyn Fn(&Type) -> bool) -> bool {
        self.members().iter().any(f)
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display(&NoClasses))
    }
}

/// Binary operators distinguished by the result-type rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArithOp {
    /// `+`.
    Add,
    /// `-`.
    Sub,
    /// `*`.
    Mul,
    /// `%`.
    Mod,
    /// `/`.
    Div,
    /// `**`.
    Pow,
    /// `\ & | ^`.
    IntLike,
    /// `<< >> >>>`.
    Shift,
}

fn int_like(t: &Type) -> bool {
    matches!(t, Type::Int | Type::Bool | Type::Null)
}

fn num_like(t: &Type) -> bool {
    matches!(t, Type::Int | Type::Real | Type::Bool | Type::Null)
}

/// Result type of an arithmetic operator (spec syntax §9.9).
pub fn arith_result(op: ArithOp, a: &Type, b: &Type) -> Type {
    if a.is_any() || b.is_any() {
        return match op {
            ArithOp::Div => Type::Real,
            _ => Type::Any,
        };
    }
    match op {
        ArithOp::Div => Type::Real,
        // Oracle: `null ** 5` is typed (strict `var a = null a **= 5` is incompatible).
        ArithOp::Pow => {
            let all = |t: &Type, f: fn(&Type) -> bool| t.members().iter().all(f);
            if all(a, int_like) && all(b, int_like) {
                Type::Int
            } else if all(a, num_like) && all(b, num_like) {
                Type::Real
            } else {
                Type::Any
            }
        }
        ArithOp::IntLike => {
            let (a2, b2) = (a.without_null(), b.without_null());
            let big = |t: &Type| t.any_member(&|m| *m == Type::Big);
            let all_big = |t: &Type| t.all_in(&|m| *m == Type::Big);
            if all_big(&a2) || all_big(&b2) {
                Type::Big
            } else if big(&a2) || big(&b2) {
                Type::union(vec![Type::Int, Type::Big])
            } else {
                Type::Int
            }
        }
        ArithOp::Shift => {
            let a2 = a.without_null();
            if a2 == Type::Big {
                Type::Big
            } else {
                Type::Int
            }
        }
        ArithOp::Add | ArithOp::Sub | ArithOp::Mul | ArithOp::Mod => {
            let am = a.members();
            let bm = b.members();
            let mut out = Vec::new();
            for x in &am {
                for y in &bm {
                    out.push(arith_pair(op, x, y));
                }
            }
            Type::union(out)
        }
    }
}

fn arith_pair(op: ArithOp, a: &Type, b: &Type) -> Type {
    let numlike_or_big = |t: &Type| num_like(t) || *t == Type::Big;
    if (*a == Type::Big && numlike_or_big(b)) || (*b == Type::Big && numlike_or_big(a)) {
        return Type::Big;
    }
    if int_like(a) && int_like(b) {
        return Type::Int;
    }
    if num_like(a) && num_like(b) {
        return Type::Real;
    }
    if op != ArithOp::Add {
        return Type::Any;
    }
    if *a == Type::Str || *b == Type::Str {
        return Type::Str;
    }
    match (a, b) {
        (Type::Array(x), Type::Array(y)) => Type::Array(Box::new(elem_union(x, y))),
        (Type::Array(x), y) => Type::Array(Box::new(elem_union(x, y))),
        (Type::Set(x), Type::Set(y)) => Type::Set(Box::new(elem_union(x, y))),
        (Type::Set(x), y) => Type::Set(Box::new(elem_union(x, y))),
        (Type::Map(k1, v1), Type::Map(k2, v2)) => {
            Type::Map(Box::new(elem_union(k1, k2)), Box::new(elem_union(v1, v2)))
        }
        _ => Type::Any,
    }
}

fn elem_union(a: &Type, b: &Type) -> Type {
    match (a, b) {
        (Type::Empty, x) | (x, Type::Empty) => x.clone(),
        _ => Type::union(vec![a.clone(), b.clone()]),
    }
}

/// Whether a type is castable to `real` or `boolean` (used by `UNKNOWN_OPERATOR`).
pub fn numeric_castable(t: &Type, h: &dyn Hierarchy) -> bool {
    Type::Real.accepts(t, h) != Cast::Incompatible || Type::Bool.accepts(t, h) != Cast::Incompatible
}
