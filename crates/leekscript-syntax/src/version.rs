//! Language versions and parse options.

/// A LeekScript language version.
///
/// Versions 1–3 are the legacy versions (`docs/spec/legacy.md`), 4 is the default and highest
/// public version, 5 is unreleased. Variants are declared in increasing order, so the derived
/// ordering is the numeric one; the parser compares versions through [`Version::at_least`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Version {
    /// Version 1 (legacy: no classes, `@` references, case-insensitive keywords).
    V1,
    /// Version 2 (legacy: classes and objects, case-insensitive keywords).
    V2,
    /// Version 3 (legacy: case-sensitive keywords, `switch`, reserved words).
    V3,
    /// Version 4 (the default and highest public version).
    #[default]
    V4,
    /// Version 5 (unreleased, allow-listed owners only).
    V5,
}

impl Version {
    /// The numeric version (1 to 5).
    pub fn number(self) -> u32 {
        match self {
            Version::V1 => 1,
            Version::V2 => 2,
            Version::V3 => 3,
            Version::V4 => 4,
            Version::V5 => 5,
        }
    }

    /// The version with the given number, if implemented.
    pub fn from_number(n: u32) -> Option<Self> {
        match n {
            1 => Some(Version::V1),
            2 => Some(Version::V2),
            3 => Some(Version::V3),
            4 => Some(Version::V4),
            5 => Some(Version::V5),
            _ => None,
        }
    }

    /// Every implemented version, in increasing order.
    pub const ALL: [Version; 5] = [
        Version::V1,
        Version::V2,
        Version::V3,
        Version::V4,
        Version::V5,
    ];

    /// `true` for the legacy versions 1–3 (legacy arrays, loose `==`, …).
    pub fn is_legacy(self) -> bool {
        !self.at_least(4)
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
    /// lsx sources (crate `leekscript-lsx`): `include` stays available in version 5 and the
    /// lsx annotations (`inline`, `comptime`, `define`, `cfg`, `record`) are known and take
    /// literal arguments in every version.
    pub lsx: bool,
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self {
            version: Version::V4,
            strict: false,
            allow_unreleased: true,
            lsx: false,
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
