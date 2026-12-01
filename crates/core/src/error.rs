//! Crate-level error type.

use std::path::PathBuf;

/// Errors produced by `unity-explorer-core`.
///
/// Game files are untrusted input: every malformed-data condition is reported
/// through this type rather than by panicking.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An I/O operation on a specific path failed.
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// An I/O operation without an associated path failed.
    #[error("I/O error: {0}")]
    IoRaw(#[from] std::io::Error),

    /// A Unity serialized file, bundle or object could not be parsed.
    #[error("failed to parse {what}: {detail}")]
    Parse { what: String, detail: String },

    /// The data is structurally invalid (bad offsets, sizes, counts...).
    #[error("malformed data: {0}")]
    Malformed(String),

    /// The data is valid but uses a feature/format we do not handle yet.
    #[error("unsupported: {0}")]
    Unsupported(String),

    /// A streamed resource (`.resS` / `.resource`) could not be located.
    #[error("resource file not found: {0}")]
    ResourceNotFound(String),

    /// Writing an output format (PNG, glTF, ...) failed.
    #[error("encoding {format} failed: {detail}")]
    Encode {
        format: &'static str,
        detail: String,
    },

    /// No object with this path ID exists in the file.
    #[error("object with path ID {0} not found")]
    ObjectNotFound(i64),

    /// The operation was cancelled through a [`crate::Progress`].
    #[error("cancelled")]
    Cancelled,

    /// A third-party parser/decoder panicked on malformed input; the panic
    /// was caught and converted into this error.
    #[error("{context} panicked on malformed input: {message}")]
    Panicked { context: String, message: String },
}

/// Crate-level result alias.
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Error::Io {
            path: path.into(),
            source,
        }
    }

    pub(crate) fn parse(what: impl Into<String>, detail: impl std::fmt::Display) -> Self {
        Error::Parse {
            what: what.into(),
            detail: detail.to_string(),
        }
    }

    pub(crate) fn malformed(detail: impl Into<String>) -> Self {
        Error::Malformed(detail.into())
    }
}
