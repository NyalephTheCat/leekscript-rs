//! Static signatures of the standard library functions (return and parameter types), used to
//! type calls and to check arguments (spec syntax §9.5 rules 20–21, stdlib §1.2).
//!
//! Only the types matter here; arities, costs and version gates come from the runtime
//! registry. Functions not listed are typed `any → any`.

use crate::types::{FnType, Type};

/// One overload ("version") of a library function.
#[derive(Debug, Clone)]
pub struct Sig {
    /// Parameter types.
    pub params: Vec<Type>,
    /// Return type.
    pub ret: Type,
}

fn sig(params: &[Type], ret: Type) -> Sig {
    Sig {
        params: params.to_vec(),
        ret,
    }
}

fn arr() -> Type {
    Type::any_array()
}

fn map() -> Type {
    Type::any_map()
}

fn set() -> Type {
    Type::Set(Box::new(Type::Any))
}

fn itv() -> Type {
    Type::Interval(Box::new(Type::Any))
}

fn fun() -> Type {
    Type::Function(Box::new(FnType {
        params: Vec::new(),
        min: 0,
        max: usize::MAX,
        ret: Type::Any,
    }))
}

/// The overloads of a library function (empty when unknown).
pub fn signatures(name: &str) -> Vec<Sig> {
    use Type::*;
    let num = || Type::union(vec![Int, Real]);
    match name {
        "abs" => vec![sig(&[Int], Int), sig(&[Real], Real), sig(&[Big], Big)],
        "min" | "max" => vec![
            sig(&[Real, Real], Real),
            sig(&[Int, Int], Int),
            sig(&[Big, Big], Big),
        ],
        "cos" | "sin" | "tan" | "acos" | "asin" | "atan" | "toRadians" | "toDegrees" | "sqrt"
        | "cbrt" | "exp" | "log" | "log10" | "log2" => vec![sig(&[Real], Real)],
        "atan2" | "hypot" => vec![sig(&[Real, Real], Real)],
        "pow" => vec![sig(&[Real, Real], Real)],
        "floor" | "ceil" | "round" => vec![sig(&[Real], Int), sig(&[Int], Int)],
        "signum" => vec![sig(&[Real], Int)],
        "rand" => vec![sig(&[], Real)],
        "randInt" => vec![sig(&[Int, Int], Int)],
        "randReal" | "randFloat" => vec![sig(&[Real, Real], Real)],
        "toFixed" => vec![sig(&[Real, Int], Str)],
        "string" => vec![sig(&[Any], Str)],
        "number" => vec![sig(&[Any], num())],
        "typeOf" => vec![sig(&[Any], Int)],
        "clone" => vec![sig(&[Any], Any), sig(&[Any, Int], Any)],
        "length" => vec![sig(&[Str], Int)],
        "charAt" => vec![sig(&[Str, Int], Str.nullable())],
        "substring" => vec![sig(&[Str, Int], Str), sig(&[Str, Int, Int], Str)],
        "replace" => vec![sig(&[Str, Str, Str], Str)],
        "indexOf" => vec![sig(&[Str, Str], Int), sig(&[Str, Str, Int], Int)],
        "contains" | "startsWith" | "endsWith" => vec![sig(&[Str, Str], Bool)],
        "split" => vec![
            sig(&[Str, Str], Array(Box::new(Str))),
            sig(&[Str, Str, Int], Array(Box::new(Str))),
        ],
        "toLower" | "toUpper" | "trim" => vec![sig(&[Str], Str)],
        "codePointAt" => vec![sig(&[Str], Int), sig(&[Str, Int], Int)],
        "count" => vec![sig(&[arr()], Int)],
        "isEmpty" => vec![sig(&[arr()], Bool)],
        "push" | "unshift" => vec![sig(&[arr(), Any], Void)],
        "pushAll" => vec![sig(&[arr(), arr()], Void)],
        "pop" | "shift" => vec![sig(&[arr()], Any)],
        "remove" => vec![sig(&[arr(), Int], Any)],
        "insert" => vec![sig(&[arr(), Any, Int], Void)],
        "join" => vec![sig(&[arr(), Str], Str)],
        "inArray" => vec![sig(&[arr(), Any], Bool)],
        "search" => vec![sig(&[arr(), Any], Any), sig(&[arr(), Any, Int], Any)],
        "sum" | "average" => vec![sig(&[arr()], Real)],
        "arrayMin" | "arrayMax" => vec![sig(&[arr()], Any)],
        "arrayMap" | "arrayFilter" => vec![sig(&[arr(), fun()], arr())],
        "arraySort" => vec![sig(&[arr()], arr()), sig(&[arr(), fun()], arr())],
        "arrayConcat" => vec![sig(&[arr(), arr()], arr())],
        "getSourceLine" => vec![sig(&[], Int)],
        // Oracle: start and end accept anything (null included), the step is an integer.
        "arraySlice" => vec![
            sig(&[arr(), Any], arr()),
            sig(&[arr(), Any, Any], arr()),
            sig(&[arr(), Any, Any, Int], arr()),
        ],
        "mapSize" => vec![sig(&[map()], Int)],
        "mapIsEmpty" | "mapContainsKey" | "mapContains" => vec![sig(&[map(), Any], Bool)],
        "mapKeys" | "mapValues" => vec![sig(&[map()], arr())],
        "setSize" => vec![sig(&[set()], Int)],
        "setContains" | "setIsEmpty" => vec![sig(&[set(), Any], Bool)],
        "intervalMin" | "intervalMax" => {
            vec![sig(&[Interval(Box::new(Int))], Int), sig(&[itv()], Real)]
        }
        "intervalSize" => vec![sig(&[Interval(Box::new(Int))], Int), sig(&[itv()], Real)],
        "intervalToArray" => vec![sig(&[itv()], arr()), sig(&[itv(), Real], arr())],
        "jsonEncode" => vec![sig(&[Any], Str)],
        "jsonDecode" => vec![sig(&[Str], Any)],
        "getOperations"
        | "getMaxOperations"
        | "getInstructionsCount"
        | "getUsedRAM"
        | "getMaxRAM"
        | "getUsedDebug"
        | "getMaxDebug"
        | "getTimestamp" => vec![sig(&[], Int)],
        "getDate" | "getTime" => vec![sig(&[], Str)],
        "bitCount" | "trailingZeros" | "bitLength" | "leadingZeros" => vec![sig(&[Int], Int)],
        "getColor" | "color" => vec![sig(&[Int, Int, Int], Int)],
        "getRed" | "getGreen" | "getBlue" => vec![sig(&[Int], Int)],
        "debug" | "debugW" | "debugE" => vec![sig(&[Any], Void)],
        _ => Vec::new(),
    }
}

/// Return type of a call to a library function with the given argument types.
pub fn return_type(name: &str, args: &[Type]) -> Type {
    let sigs = signatures(name);
    let candidates: Vec<&Sig> = sigs
        .iter()
        .filter(|s| s.params.len() == args.len())
        .collect();
    match candidates.len() {
        0 => Type::Any,
        1 => candidates[0].ret.clone(),
        _ => {
            // Exact match on the argument types, else the union of the candidates.
            for s in &candidates {
                if s.params.iter().zip(args).all(|(p, a)| p == a) {
                    return s.ret.clone();
                }
            }
            if args.iter().all(|a| !a.is_any()) {
                // `abs(integer | real)` and similar: the union of the candidate results.
                let mut out = Vec::new();
                for s in &candidates {
                    if s.params
                        .iter()
                        .zip(args)
                        .all(|(p, a)| a.members().iter().any(|m| p == m || p.is_any()))
                    {
                        out.push(s.ret.clone());
                    }
                }
                if !out.is_empty() {
                    return Type::union(out);
                }
            }
            Type::Any
        }
    }
}
