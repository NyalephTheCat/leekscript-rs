//! Errors of building and loading plugins.

use std::path::Path;

use crate::codec::CodecError;

/// Why a plugin could not be built or loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AotError {
    /// A file could not be read or written.
    Io {
        /// The file.
        path: String,
        /// The error.
        message: String,
    },
    /// The code generator failed.
    Codegen(String),
    /// A program could not be serialised.
    Encode(CodecError),
    /// The linker failed or could not be run.
    Link {
        /// The linker.
        linker: String,
        /// Its error output.
        message: String,
    },
    /// The file is not a shared library holding a LeekScript plugin.
    NotAPlugin(String),
    /// The plugin was built for another ABI version.
    AbiVersion {
        /// The plugin's.
        found: u32,
        /// This loader's.
        expected: u32,
    },
    /// The plugin was built by another toolchain version.
    Toolchain {
        /// The plugin's.
        found: String,
        /// This loader's.
        expected: String,
    },
    /// The plugin expects another table of runtime helpers.
    Helpers,
    /// The plugin was built for another target.
    Target {
        /// The plugin's.
        found: String,
        /// The host's.
        expected: String,
    },
    /// The plugin's code uses ISA features the host does not have.
    Features(Vec<String>),
    /// The payload is damaged.
    Corrupt(String),
    /// A program was compiled against another host manifest.
    Manifest {
        /// The program.
        program: String,
        /// The manifest hash it was compiled against (`None`: no host).
        found: Option<String>,
        /// The host's (`None`: no host).
        expected: Option<String>,
    },
    /// The dynamic loader refused the library.
    Library(String),
    /// The library loaded at this path is not the file that was checked (another version
    /// of it is already loaded in this process).
    Changed,
}

impl AotError {
    pub(crate) fn io(path: &Path, e: std::io::Error) -> AotError {
        AotError::Io {
            path: path.display().to_string(),
            message: e.to_string(),
        }
    }
}

impl std::fmt::Display for AotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let opt = |h: &Option<String>| h.clone().unwrap_or_else(|| "none".into());
        match self {
            AotError::Io { path, message } => write!(f, "{path}: {message}"),
            AotError::Codegen(e) => write!(f, "code generation failed: {e}"),
            AotError::Encode(e) => write!(f, "cannot serialise the program: {e}"),
            AotError::Link { linker, message } => write!(f, "linking failed ({linker}): {message}"),
            AotError::NotAPlugin(why) => write!(f, "not a LeekScript plugin: {why}"),
            AotError::AbiVersion { found, expected } => write!(
                f,
                "plugin ABI version {found}, this loader supports version {expected}: rebuild the plugin"
            ),
            AotError::Toolchain { found, expected } => write!(
                f,
                "plugin built by `{found}`, this loader is `{expected}`: rebuild the plugin"
            ),
            AotError::Helpers => f.write_str(
                "the plugin expects another table of runtime helpers: rebuild the plugin",
            ),
            AotError::Target { found, expected } => {
                write!(f, "plugin built for {found}, this host is {expected}")
            }
            AotError::Features(missing) => write!(
                f,
                "the plugin's code needs CPU features this host lacks: {}",
                missing.join(", ")
            ),
            AotError::Corrupt(why) => write!(f, "damaged plugin: {why}"),
            AotError::Manifest {
                program,
                found,
                expected,
            } => write!(
                f,
                "program `{program}` was compiled against host manifest {}, this host's is {}",
                opt(found),
                opt(expected)
            ),
            AotError::Library(e) => write!(f, "cannot load the library: {e}"),
            AotError::Changed => {
                f.write_str("another version of this plugin file is already loaded in this process")
            }
        }
    }
}

impl std::error::Error for AotError {}

impl From<leekscript_jit::JitError> for AotError {
    fn from(e: leekscript_jit::JitError) -> Self {
        AotError::Codegen(e.to_string())
    }
}
