//! Error types for native clone operations.
//!
//! Ported from `packages/native/src/error.rs` with the napi `From<CloneError>
//! for napi::Error` impl removed (this crate is a plain Rust dependency, not an
//! N-API addon). The variants — including the security-critical
//! [`CloneError::UnsupportedFileType`] — are preserved exactly.

use thiserror::Error;

#[derive(Error, Debug)]
pub enum CloneError {
    #[error("{operation} failed: {message} (errno {errno})")]
    SystemError {
        operation: &'static str,
        message: String,
        errno: i32,
    },

    #[error("Path is empty")]
    EmptyPath,

    #[error("Path contains invalid UTF-8")]
    InvalidUtf8,

    #[error("Path contains null bytes")]
    NullByte,

    // SECURITY: Prevents cloning of symlinks, device files, sockets, and FIFOs
    // OWASP A01:2021 - Broken Access Control
    #[error("Unsupported file type: {file_type} (only regular files and directories are allowed)")]
    UnsupportedFileType { file_type: &'static str },

    /// A directory copy stopped at the entry named in `message`.
    #[error("Directory copy failed: {message}")]
    TreeCopy { message: String },

    /// Native clone is not supported on this platform (any clone on a non
    /// macOS/Linux target). Distinct from
    /// [`CloneError::UnsupportedFileType`]: the caller MAY fall back to another
    /// strategy on this, but must NOT fall back on `UnsupportedFileType`.
    #[error("Native clone unsupported: {0}")]
    Unsupported(&'static str),
}

impl CloneError {
    pub fn from_errno(operation: &'static str, errno: i32) -> Self {
        let message = std::io::Error::from_raw_os_error(errno).to_string();
        Self::SystemError {
            operation,
            message,
            errno,
        }
    }
}

pub type CloneResult<T> = std::result::Result<T, CloneError>;
