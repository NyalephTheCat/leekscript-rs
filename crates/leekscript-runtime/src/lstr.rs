//! Immutable UTF-16 strings.
//!
//! Spec (semantics §2.6): a LeekScript string is an immutable sequence of UTF-16 code units;
//! length, indexing, slicing and ordering all work on code units, and lone surrogates are
//! representable (e.g. `charAt` on half of a surrogate pair).

use std::fmt;
use std::rc::Rc;

/// An immutable, cheaply clonable UTF-16 string (Java `String` semantics).
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LStr(Rc<[u16]>);

impl LStr {
    /// Builds a string from UTF-16 code units.
    pub fn from_units(units: Vec<u16>) -> Self {
        LStr(Rc::from(units))
    }

    /// Builds a string from a slice of UTF-16 code units.
    pub fn from_slice(units: &[u16]) -> Self {
        LStr(Rc::from(units))
    }

    /// The empty string.
    pub fn empty() -> Self {
        LStr(Rc::from(Vec::new()))
    }

    /// The UTF-16 code units.
    pub fn units(&self) -> &[u16] {
        &self.0
    }

    /// Length in UTF-16 code units (Java `String.length()`).
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the string has no code unit.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Lossy conversion to a Rust string (lone surrogates become U+FFFD).
    pub fn to_string_lossy(&self) -> String {
        String::from_utf16_lossy(&self.0)
    }

    /// Whether this string equals the given ASCII/Unicode Rust string.
    pub fn eq_str(&self, s: &str) -> bool {
        let mut it = s.encode_utf16();
        for &u in self.0.iter() {
            if it.next() != Some(u) {
                return false;
            }
        }
        it.next().is_none()
    }

    /// Whether both are the same string object (Java reference identity, `a == b` on
    /// `String`s).
    pub fn same_object(&self, other: &LStr) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// Concatenation of two strings.
    pub fn concat(&self, other: &LStr) -> LStr {
        let mut v = Vec::with_capacity(self.len() + other.len());
        v.extend_from_slice(&self.0);
        v.extend_from_slice(&other.0);
        LStr::from_units(v)
    }
}

impl From<&str> for LStr {
    fn from(s: &str) -> Self {
        LStr::from_units(s.encode_utf16().collect())
    }
}

impl From<String> for LStr {
    fn from(s: String) -> Self {
        LStr::from(s.as_str())
    }
}

impl fmt::Display for LStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_string_lossy())
    }
}

impl fmt::Debug for LStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.to_string_lossy())
    }
}

/// Appends a Rust string to a UTF-16 buffer.
pub fn push_str(buf: &mut Vec<u16>, s: &str) {
    buf.extend(s.encode_utf16());
}

/// Encodes a Rust string as UTF-16 code units.
pub fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}
