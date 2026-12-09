//! Project configuration: `leekscript.toml` and the host manifest.
//!
//! A project is the directory holding a `leekscript.toml` (found in a file's directory or any
//! parent). Every key is optional:
//!
//! ```toml
//! version = 4                              # default version of files without a pragma
//! strict = false                           # default strict mode
//! manifest = ".leekscript/manifest.json"   # host manifest, relative to this file
//! [format]
//! indent-style = "tabs"                    # or "spaces"
//! indent-width = 4
//! max-width = 100
//! brace-style = "same-line"                # or "next-line"
//! ```
//!
//! The host manifest (the functions and constants a host such as the Leek Wars fight engine
//! offers) is found by [`resolve_manifest`]: an explicit path (editor setting, CLI flag), else
//! `manifest` in `leekscript.toml`, else `<project root>/.leekscript/manifest.json`.

use std::path::{Path, PathBuf};

use leekscript_host::HostManifest;
use serde::Deserialize;

/// Name of the project configuration file.
pub const CONFIG_FILE: &str = "leekscript.toml";

/// Default manifest location, relative to the project root.
pub const DEFAULT_MANIFEST: &str = ".leekscript/manifest.json";

/// The contents of a `leekscript.toml`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectConfig {
    /// Default language version (1 to 5) of files without a `// @version` pragma.
    pub version: Option<u32>,
    /// Default strict mode.
    pub strict: Option<bool>,
    /// Host manifest path, relative to the configuration file's directory.
    pub manifest: Option<PathBuf>,
    /// Formatter options.
    pub format: leekscript_fmt::Config,
}

impl ProjectConfig {
    /// Parses the text of a `leekscript.toml`.
    pub fn parse(text: &str) -> Result<ProjectConfig, String> {
        let config: ProjectConfig = toml::from_str(text).map_err(|e| e.to_string())?;
        if let Some(v) = config.version
            && !(1..=5).contains(&v)
        {
            return Err(format!("version {v} is not between 1 and 5"));
        }
        Ok(config)
    }

    /// Reads a `leekscript.toml`.
    pub fn load(path: &Path) -> Result<ProjectConfig, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        ProjectConfig::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Finds the `leekscript.toml` of `start` (a file or a directory): in its directory or the
    /// nearest parent. Returns the project root (the file's directory) and the configuration;
    /// a file that does not parse counts as an empty configuration.
    pub fn discover(start: &Path) -> Option<(PathBuf, ProjectConfig)> {
        Self::discover_checked(start).map(|(root, config)| (root, config.unwrap_or_default()))
    }

    /// Like [`ProjectConfig::discover`], keeping the error of a file that does not parse.
    pub fn discover_checked(start: &Path) -> Option<(PathBuf, Result<ProjectConfig, String>)> {
        let mut dir = if start.is_dir() {
            Some(start)
        } else {
            start.parent()
        };
        while let Some(d) = dir {
            let file = d.join(CONFIG_FILE);
            if file.is_file() {
                return Some((d.to_path_buf(), ProjectConfig::load(&file)));
            }
            dir = d.parent();
        }
        None
    }

    /// The language version as a [`leekscript_syntax::Version`].
    pub fn language_version(&self) -> Option<leekscript_syntax::Version> {
        self.version
            .and_then(leekscript_syntax::Version::from_number)
    }
}

/// The manifest to use: `explicit` (an editor setting or command-line flag) if given, else
/// the `manifest` of the project configuration (relative to `root`), else
/// `<root>/.leekscript/manifest.json` if it exists. `None` when there is none: only the
/// standard library is known.
pub fn resolve_manifest(
    explicit: Option<&Path>,
    root: Option<&Path>,
    config: Option<&ProjectConfig>,
) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }
    if let (Some(root), Some(m)) = (root, config.and_then(|c| c.manifest.as_ref())) {
        return Some(root.join(m));
    }
    let default = root?.join(DEFAULT_MANIFEST);
    default.is_file().then_some(default)
}

/// Reads and validates a host manifest (JSON, the `leekscript-host` format).
pub fn load_manifest(path: &Path) -> Result<HostManifest, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let manifest: HostManifest =
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    manifest
        .validate()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_every_key() {
        let c = ProjectConfig::parse(
            "version = 5\nstrict = true\nmanifest = \"m.json\"\n[format]\nindent-style = \"spaces\"\nindent-width = 2\nmax-width = 80\nbrace-style = \"next-line\"\n",
        )
        .unwrap();
        assert_eq!(c.version, Some(5));
        assert_eq!(c.strict, Some(true));
        assert_eq!(c.manifest.as_deref(), Some(Path::new("m.json")));
        assert_eq!(c.format.indent_width, 2);
        assert_eq!(c.format.max_width, 80);
        assert_eq!(c.format.indent_style, leekscript_fmt::IndentStyle::Spaces);
        assert_eq!(c.format.brace_style, leekscript_fmt::BraceStyle::NextLine);
        assert_eq!(ProjectConfig::parse("").unwrap(), ProjectConfig::default());
        assert!(ProjectConfig::parse("version = 9").is_err());
        assert!(ProjectConfig::parse("colour = 1").is_err());
    }

    #[test]
    fn manifest_resolution_order() {
        let root = Path::new("/p");
        let c = ProjectConfig {
            manifest: Some("x/m.json".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_manifest(Some(Path::new("/e.json")), Some(root), Some(&c)),
            Some(PathBuf::from("/e.json"))
        );
        assert_eq!(
            resolve_manifest(None, Some(root), Some(&c)),
            Some(PathBuf::from("/p/x/m.json"))
        );
        assert_eq!(resolve_manifest(None, None, None), None);
    }
}
