//! Language versions and parse options.

/// A LeekScript language version.
///
/// Only versions 4 and 5 are implemented. The parser compares versions through
/// [`Version::number`], so versions 1–3 can be added as further variants later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Version {
    /// Version 4 (the default and highest public version).
    #[default]
    V4,
    /// Version 5 (unreleased, allow-listed owners only).
    V5,
}

impl Version {
    /// The numeric version (4 or 5).
    pub fn number(self) -> u32 {
        match self {
            Version::V4 => 4,
            Version::V5 => 5,
        }
    }

    /// The version with the given number, if implemented.
    pub fn from_number(n: u32) -> Option<Self> {
        match n {
            4 => Some(Version::V4),
            5 => Some(Version::V5),
            _ => None,
        }
    }

    /// `true` when this version is at least `n`.
    pub fn at_least(self, n: u32) -> bool {
        self.number() >= n
    }
}

/// Options of [`crate::parse`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ParseOptions {
    /// Language version requested by the host (may be overridden by a `// @version` pragma).
    pub version: Version,
    /// Strict mode requested by the host (may be turned on by a `// @strict` pragma). Strict mode
    /// never changes the grammar (spec §0.1 rule 3); it is carried through to [`crate::Parsed`].
    pub strict: bool,
    /// Whether the owner may use unreleased versions (version 5); this bounds the values a
    /// `// @version` pragma accepts (spec §1.2).
    pub allow_unreleased: bool,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self {
            version: Version::V4,
            strict: false,
            allow_unreleased: true,
        }
    }
}

impl ParseOptions {
    /// Options for the given version, non-strict.
    pub fn new(version: Version) -> Self {
        Self {
            version,
            ..Self::default()
        }
    }
}
