//! Host manifests (unofficial, clean-room): the functions and constants a host (a game
//! engine, a test harness…) offers to LeekScript programs, described as **data**.
//!
//! A [`HostManifest`] lists:
//!
//! * [`HostFunction`]s — a stable numeric [`FnId`] (what compiled code and the interpreter
//!   dispatch on), a name, typed parameters (the first [`HostFunction::min_args`] required),
//!   a result type, a fixed operation cost charged at the call site, and the range of language
//!   versions where the name exists (`since` … `until`, with an optional replacement name
//!   reported when it was removed);
//! * [`HostConstant`]s — a name, an integer / real / string value and a version range.
//!
//! The toolchain knows nothing about any particular host: the analysis resolves names and
//! checks arities against a manifest, the interpreter dispatches calls by id to the host's
//! implementation. [`HostManifest::hash`] is the identity of the contract (a stable content
//! hash, independent of the order of the entries), so a host can refuse a program compiled
//! against another one.
//!
//! ```
//! use leekscript_host::{FnId, HostFunction, HostManifest, HostType};
//!
//! let mut m = HostManifest::new("test", "1");
//! m.functions.push(
//!     HostFunction::new(FnId(1), "getLife", HostType::Int)
//!         .param("entity", HostType::Int.nullable())
//!         .optional_from(0)
//!         .cost(15),
//! );
//! assert!(m.validate().is_ok());
//! let json = serde_json::to_string(&m).unwrap();
//! let back: HostManifest = serde_json::from_str(&json).unwrap();
//! assert_eq!(back.hash(), m.hash());
//! ```

use std::collections::HashMap;
use std::fmt;

use serde::{Deserialize, Serialize};

mod hash;
mod types;

pub use hash::ManifestHash;
pub use types::{HostType, TypeParseError};

/// Lowest language version.
pub const MIN_VERSION: u8 = 1;
/// Highest language version.
pub const MAX_VERSION: u8 = 5;

/// Identifier of a host function: stable across manifest revisions, used for dispatch.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(transparent)]
pub struct FnId(pub u32);

impl fmt::Display for FnId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.0)
    }
}

/// A parameter of a host function.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostParam {
    /// Name (documentation and diagnostics only).
    pub name: String,
    /// Declared type.
    #[serde(rename = "type", default = "any")]
    pub ty: HostType,
}

fn any() -> HostType {
    HostType::Any
}

fn one() -> u8 {
    MIN_VERSION
}

fn is_one(v: &u8) -> bool {
    *v == MIN_VERSION
}

fn is_zero(v: &i64) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// A function offered by the host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostFunction {
    /// Dispatch identifier (unique in the manifest).
    pub id: FnId,
    /// Name in LeekScript.
    pub name: String,
    /// Parameters, in order.
    #[serde(default)]
    pub params: Vec<HostParam>,
    /// Number of required arguments (the others are optional); `None` = all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_args: Option<usize>,
    /// Result type.
    #[serde(rename = "return", default = "any")]
    pub ret: HostType,
    /// Fixed operation cost, charged at the call site like a library function's (operations
    /// spec §4.1); dynamic charges are the implementation's business.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cost: i64,
    /// First language version where the function exists.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub since: u8,
    /// Last language version where the function exists (`None`: still available).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u8>,
    /// Deprecated (documentation only: no diagnostic is attached to it).
    #[serde(default, skip_serializing_if = "is_false")]
    pub deprecated: bool,
    /// Replacement name, reported when the function is used after `until`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement: Option<String>,
    /// The first argument names a file of the AI and must be a string literal, like
    /// `fileRead`'s (`FILE_PATH_EXPECTED` otherwise, syntax §4.11).
    #[serde(default, skip_serializing_if = "is_false")]
    pub file_argument: bool,
}

impl HostFunction {
    /// A function without parameters, cost 0, available in every version.
    pub fn new(id: FnId, name: impl Into<String>, ret: HostType) -> Self {
        HostFunction {
            id,
            name: name.into(),
            params: Vec::new(),
            min_args: None,
            ret,
            cost: 0,
            since: MIN_VERSION,
            until: None,
            deprecated: false,
            replacement: None,
            file_argument: false,
        }
    }

    /// Marks the first argument as a file path literal ([`HostFunction::file_argument`]).
    pub fn file_argument(mut self) -> Self {
        self.file_argument = true;
        self
    }

    /// Adds a parameter.
    pub fn param(mut self, name: impl Into<String>, ty: HostType) -> Self {
        self.params.push(HostParam {
            name: name.into(),
            ty,
        });
        self
    }

    /// Makes the parameters from index `n` on optional.
    pub fn optional_from(mut self, n: usize) -> Self {
        self.min_args = Some(n);
        self
    }

    /// Sets the fixed cost.
    pub fn cost(mut self, cost: i64) -> Self {
        self.cost = cost;
        self
    }

    /// Sets the version range (`until` inclusive).
    pub fn versions(mut self, since: u8, until: Option<u8>) -> Self {
        self.since = since;
        self.until = until;
        self
    }

    /// Sets the replacement reported after `until`.
    pub fn replaced_by(mut self, name: impl Into<String>) -> Self {
        self.replacement = Some(name.into());
        self
    }

    /// Minimum argument count.
    pub fn min(&self) -> usize {
        self.min_args
            .unwrap_or(self.params.len())
            .min(self.params.len())
    }

    /// Maximum argument count.
    pub fn max(&self) -> usize {
        self.params.len()
    }

    /// Whether the function exists in `version`.
    pub fn available_in(&self, version: u8) -> bool {
        in_range(version, self.since, self.until)
    }
}

/// The value of a host constant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ConstValue {
    /// An integer.
    Int(i64),
    /// A real.
    Real(f64),
    /// A string.
    String(String),
}

/// A constant offered by the host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostConstant {
    /// Name in LeekScript.
    pub name: String,
    /// Value.
    pub value: ConstValue,
    /// First language version where the constant exists.
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub since: u8,
    /// Last language version where the constant exists (`None`: still available).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u8>,
}

impl HostConstant {
    /// A constant available in every version.
    pub fn new(name: impl Into<String>, value: ConstValue) -> Self {
        HostConstant {
            name: name.into(),
            value,
            since: MIN_VERSION,
            until: None,
        }
    }

    /// Whether the constant exists in `version`.
    pub fn available_in(&self, version: u8) -> bool {
        in_range(version, self.since, self.until)
    }
}

fn in_range(v: u8, since: u8, until: Option<u8>) -> bool {
    v >= since && until.is_none_or(|u| v <= u)
}

fn overlap(a: (u8, Option<u8>), b: (u8, Option<u8>)) -> bool {
    let end = |u: Option<u8>| u.unwrap_or(u8::MAX);
    a.0 <= end(b.1) && b.0 <= end(a.1)
}

/// The functions and constants a host offers.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct HostManifest {
    /// Host name (metadata, not part of the hash).
    pub name: String,
    /// Host revision (metadata, not part of the hash).
    pub version: String,
    /// Functions.
    #[serde(default)]
    pub functions: Vec<HostFunction>,
    /// Constants.
    #[serde(default)]
    pub constants: Vec<HostConstant>,
}

/// An inconsistency found by [`HostManifest::validate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    /// Two functions share an id.
    DuplicateId(FnId),
    /// Two entries share a name over overlapping version ranges.
    Overlap(String),
    /// A version range is empty or outside 1..=5.
    BadVersions(String),
    /// `min_args` exceeds the parameter count.
    BadArity(String),
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ManifestError::DuplicateId(id) => write!(f, "duplicate function id {id}"),
            ManifestError::Overlap(n) => write!(f, "`{n}` is defined twice for some version"),
            ManifestError::BadVersions(n) => write!(f, "`{n}` has an invalid version range"),
            ManifestError::BadArity(n) => write!(f, "`{n}`: min_args exceeds the parameters"),
        }
    }
}

impl std::error::Error for ManifestError {}

impl HostManifest {
    /// An empty manifest.
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        HostManifest {
            name: name.into(),
            version: version.into(),
            functions: Vec::new(),
            constants: Vec::new(),
        }
    }

    /// Checks the manifest: unique ids, no name defined twice for one version (functions and
    /// constants share the namespace), valid version ranges and arities.
    pub fn validate(&self) -> Result<(), ManifestError> {
        let mut ids = HashMap::new();
        let mut ranges: HashMap<&str, Vec<(u8, Option<u8>)>> = HashMap::new();
        let check_range = |name: &str, since: u8, until: Option<u8>| {
            let ok = (MIN_VERSION..=MAX_VERSION).contains(&since)
                && until.is_none_or(|u| u >= since && u <= MAX_VERSION);
            if ok {
                Ok(())
            } else {
                Err(ManifestError::BadVersions(name.to_string()))
            }
        };
        let entries = self
            .functions
            .iter()
            .map(|f| (f.name.as_str(), f.since, f.until))
            .chain(
                self.constants
                    .iter()
                    .map(|c| (c.name.as_str(), c.since, c.until)),
            );
        for (name, since, until) in entries {
            check_range(name, since, until)?;
            let list = ranges.entry(name).or_default();
            if list.iter().any(|r| overlap(*r, (since, until))) {
                return Err(ManifestError::Overlap(name.to_string()));
            }
            list.push((since, until));
        }
        for f in &self.functions {
            if ids.insert(f.id, ()).is_some() {
                return Err(ManifestError::DuplicateId(f.id));
            }
            if f.min_args.is_some_and(|m| m > f.params.len()) {
                return Err(ManifestError::BadArity(f.name.clone()));
            }
        }
        Ok(())
    }

    /// The content hash: functions (by id) and constants (by name and version), every field
    /// except the manifest's own `name` and `version`.
    pub fn hash(&self) -> ManifestHash {
        hash::manifest_hash(self)
    }

    /// The function with this id.
    pub fn function(&self, id: FnId) -> Option<&HostFunction> {
        self.functions.iter().find(|f| f.id == id)
    }

    /// A name index for lookups by name and version.
    pub fn index(&self) -> ManifestIndex<'_> {
        ManifestIndex::new(self)
    }
}

/// Result of [`ManifestIndex::function`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FunctionLookup<'m> {
    /// Available in the requested version.
    Found(&'m HostFunction),
    /// Only in later versions (`since` is the first one).
    NotAvailable {
        /// First version where it exists.
        since: u8,
    },
    /// Removed: last available in `until`, possibly replaced.
    Removed {
        /// Last version where it existed.
        until: u8,
        /// Replacement name.
        replacement: Option<&'m str>,
    },
    /// No function of that name.
    Unknown,
}

/// Name index over a [`HostManifest`].
#[derive(Debug, Clone)]
pub struct ManifestIndex<'m> {
    manifest: &'m HostManifest,
    functions: HashMap<&'m str, Vec<usize>>,
    constants: HashMap<&'m str, Vec<usize>>,
}

impl<'m> ManifestIndex<'m> {
    /// Indexes a manifest.
    pub fn new(manifest: &'m HostManifest) -> Self {
        let mut functions: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, f) in manifest.functions.iter().enumerate() {
            functions.entry(&f.name).or_default().push(i);
        }
        let mut constants: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, c) in manifest.constants.iter().enumerate() {
            constants.entry(&c.name).or_default().push(i);
        }
        ManifestIndex {
            manifest,
            functions,
            constants,
        }
    }

    /// The indexed manifest.
    pub fn manifest(&self) -> &'m HostManifest {
        self.manifest
    }

    /// Whether some version has a function of that name.
    pub fn has_function(&self, name: &str) -> bool {
        self.functions.contains_key(name)
    }

    /// Looks a function up by name for a language version.
    pub fn function(&self, name: &str, version: u8) -> FunctionLookup<'m> {
        let Some(list) = self.functions.get(name) else {
            return FunctionLookup::Unknown;
        };
        let fns = list.iter().map(|&i| &self.manifest.functions[i]);
        if let Some(f) = fns.clone().find(|f| f.available_in(version)) {
            return FunctionLookup::Found(f);
        }
        let removed = fns
            .clone()
            .filter(|f| f.until.is_some_and(|u| u < version))
            .max_by_key(|f| f.until);
        if let Some(f) = removed {
            return FunctionLookup::Removed {
                until: f.until.unwrap_or(MAX_VERSION),
                replacement: f.replacement.as_deref(),
            };
        }
        let since = fns.map(|f| f.since).min().unwrap_or(MIN_VERSION);
        FunctionLookup::NotAvailable { since }
    }

    /// Looks a constant up by name for a language version.
    pub fn constant(&self, name: &str, version: u8) -> Option<&'m HostConstant> {
        self.constants
            .get(name)?
            .iter()
            .map(|&i| &self.manifest.constants[i])
            .find(|c| c.available_in(version))
    }
}
