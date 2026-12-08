//! Value types of host function parameters and results.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// The static type of a host function parameter or result.
///
/// Written in manifests as a string in LeekScript's type syntax: `any`, `void`, `null`,
/// `boolean`, `integer`, `real`, `number` (`integer | real`), `string`, `function`,
/// `Array<T>`, `Map<K, V>` and unions `T | U` (e.g. `integer | null`). `Array` alone means
/// `Array<any>`, `Map` alone `Map<any, any>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum HostType {
    /// Any value (no static information).
    Any,
    /// No value (the function returns `null`).
    Void,
    /// `null`.
    Null,
    /// `boolean`.
    Bool,
    /// `integer`.
    Int,
    /// `real`.
    Real,
    /// `number` (`integer | real`).
    Number,
    /// `string`.
    String,
    /// A function value.
    Function,
    /// `Array<T>` (a legacy array in versions 1–3).
    Array(Box<HostType>),
    /// `Map<K, V>`.
    Map(Box<HostType>, Box<HostType>),
    /// A union of at least two members.
    Union(Vec<HostType>),
}

impl HostType {
    /// `T | null`.
    pub fn nullable(self) -> HostType {
        match self {
            HostType::Union(mut v) => {
                if !v.contains(&HostType::Null) {
                    v.push(HostType::Null);
                }
                HostType::Union(v)
            }
            HostType::Null | HostType::Any => self,
            t => HostType::Union(vec![t, HostType::Null]),
        }
    }

    /// `Array<T>`.
    pub fn array(element: HostType) -> HostType {
        HostType::Array(Box::new(element))
    }

    /// `Map<K, V>`.
    pub fn map(key: HostType, value: HostType) -> HostType {
        HostType::Map(Box::new(key), Box::new(value))
    }
}

impl fmt::Display for HostType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostType::Any => f.write_str("any"),
            HostType::Void => f.write_str("void"),
            HostType::Null => f.write_str("null"),
            HostType::Bool => f.write_str("boolean"),
            HostType::Int => f.write_str("integer"),
            HostType::Real => f.write_str("real"),
            HostType::Number => f.write_str("number"),
            HostType::String => f.write_str("string"),
            HostType::Function => f.write_str("function"),
            HostType::Array(e) => write!(f, "Array<{e}>"),
            HostType::Map(k, v) => write!(f, "Map<{k}, {v}>"),
            HostType::Union(members) => {
                for (i, m) in members.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" | ")?;
                    }
                    write!(f, "{m}")?;
                }
                Ok(())
            }
        }
    }
}

impl From<HostType> for String {
    fn from(t: HostType) -> String {
        t.to_string()
    }
}

/// A malformed type string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeParseError(pub String);

impl fmt::Display for TypeParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid host type `{}`", self.0)
    }
}

impl std::error::Error for TypeParseError {}

impl FromStr for HostType {
    type Err = TypeParseError;

    fn from_str(s: &str) -> Result<HostType, TypeParseError> {
        let mut p = TypeParser {
            src: s.as_bytes(),
            pos: 0,
        };
        let t = p.union();
        p.skip_ws();
        match t {
            Some(t) if p.pos == p.src.len() => Ok(t),
            _ => Err(TypeParseError(s.to_string())),
        }
    }
}

impl TryFrom<String> for HostType {
    type Error = TypeParseError;

    fn try_from(s: String) -> Result<HostType, TypeParseError> {
        s.parse()
    }
}

struct TypeParser<'s> {
    src: &'s [u8],
    pos: usize,
}

impl TypeParser<'_> {
    fn skip_ws(&mut self) {
        while self.src.get(self.pos).is_some_and(u8::is_ascii_whitespace) {
            self.pos += 1;
        }
    }

    fn eat(&mut self, c: u8) -> bool {
        self.skip_ws();
        if self.src.get(self.pos) == Some(&c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn union(&mut self) -> Option<HostType> {
        let mut members = vec![self.single()?];
        while self.eat(b'|') {
            members.push(self.single()?);
        }
        Some(if members.len() == 1 {
            members.pop()?
        } else {
            HostType::Union(members)
        })
    }

    fn single(&mut self) -> Option<HostType> {
        self.skip_ws();
        let start = self.pos;
        while self
            .src
            .get(self.pos)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
        {
            self.pos += 1;
        }
        let word = std::str::from_utf8(&self.src[start..self.pos]).ok()?;
        Some(match word {
            "any" => HostType::Any,
            "void" => HostType::Void,
            "null" => HostType::Null,
            "boolean" | "bool" => HostType::Bool,
            "integer" | "int" => HostType::Int,
            "real" => HostType::Real,
            "number" => HostType::Number,
            "string" => HostType::String,
            "function" | "Function" => HostType::Function,
            "Array" | "array" => {
                if self.eat(b'<') {
                    let e = self.union()?;
                    if !self.eat(b'>') {
                        return None;
                    }
                    HostType::array(e)
                } else {
                    HostType::array(HostType::Any)
                }
            }
            "Map" | "map" => {
                if self.eat(b'<') {
                    let k = self.union()?;
                    if !self.eat(b',') {
                        return None;
                    }
                    let v = self.union()?;
                    if !self.eat(b'>') {
                        return None;
                    }
                    HostType::map(k, v)
                } else {
                    HostType::map(HostType::Any, HostType::Any)
                }
            }
            _ => return None,
        })
    }
}
