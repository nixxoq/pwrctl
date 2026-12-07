use std::error::Error;
use std::path::PathBuf;
use std::{fmt, io};

#[derive(Debug)]
pub enum PwrctlError {
    Io {
        path: PathBuf,
        source: io::Error,
    },
    TomlParse {
        path: PathBuf,
        source: toml::de::Error,
    },
    TomlSerialize(toml::ser::Error),
    ProfileNotFound(String),
    Validation(String),
    CommandFailed {
        program: String,
        detail: String,
    },
    PrivilegeRequired(String),
}

impl fmt::Display for PwrctlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PwrctlError::Io { path, source } => {
                write!(f, "I/O error at {}: {source}", path.display())
            }
            PwrctlError::TomlParse { path, source } => {
                write!(f, "failed to parse TOML {}: {source}", path.display())
            }
            PwrctlError::TomlSerialize(source) => {
                write!(f, "failed to serialize TOML: {source}")
            }
            PwrctlError::ProfileNotFound(name) => {
                write!(f, "profile '{name}' not found in configuration")
            }
            PwrctlError::Validation(msg) => write!(f, "configuration error: {msg}"),
            PwrctlError::CommandFailed { program, detail } => {
                write!(f, "command '{program}' failed: {detail}")
            }
            PwrctlError::PrivilegeRequired(msg) => write!(f, "root privileges required: {msg}"),
        }
    }
}

impl Error for PwrctlError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            PwrctlError::Io { source, .. } => Some(source),
            PwrctlError::TomlParse { source, .. } => Some(source),
            PwrctlError::TomlSerialize(source) => Some(source),
            PwrctlError::ProfileNotFound(_)
            | PwrctlError::Validation(_)
            | PwrctlError::CommandFailed { .. }
            | PwrctlError::PrivilegeRequired(_) => None,
        }
    }
}
