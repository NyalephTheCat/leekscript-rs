//! Formatter options.

use leekscript_syntax::Version;

/// How a level of indentation is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum IndentStyle {
    /// One tab per level.
    Tabs,
    /// [`Config::indent_width`] spaces per level.
    Spaces,
}

/// Where the opening brace of a block goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "kebab-case"))]
pub enum BraceStyle {
    /// `if (c) {` — on the line of the statement head (K&R).
    SameLine,
    /// `if (c)` then `{` on its own line (Allman).
    NextLine,
}

/// Formatter options.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default, rename_all = "kebab-case"))]
pub struct Config {
    /// Tabs or spaces.
    pub indent_style: IndentStyle,
    /// Spaces per level with [`IndentStyle::Spaces`]; the width of a tab when measuring lines.
    pub indent_width: usize,
    /// Lines longer than this are broken where the layout allows it.
    pub max_width: usize,
    /// Brace placement.
    pub brace_style: BraceStyle,
    /// Normalise and rewrap documentation comments (`/** … */` over several lines).
    pub doc_comments: bool,
    /// Language version used to read the file when it has no `// @version` pragma.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub version: Version,
    /// An lsx source (crate `leekscript-lsx`): read with the version 5 grammar and the lsx
    /// annotations.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub lsx: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            indent_style: IndentStyle::Tabs,
            indent_width: 4,
            max_width: 100,
            brace_style: BraceStyle::SameLine,
            doc_comments: true,
            version: Version::V4,
            lsx: false,
        }
    }
}
