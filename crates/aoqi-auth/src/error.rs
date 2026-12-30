//! Error types for `aoqi-auth`.
//!
//! Error messages intentionally never include raw cookie values or decrypted
//! session payloads.

use thiserror::Error;

/// Errors returned by ephemeral browser login and encrypted cookie jar operations.
#[derive(Debug, Error)]
pub enum AuthError {
    /// Underlying filesystem, process, or socket I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization or deserialization error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Windows DPAPI encryption/decryption or ciphertext integrity failure.
    #[error("DPAPI crypto error: {0}")]
    Crypto(String),

    /// Neither a preferred browser nor Microsoft Edge / Google Chrome was found.
    #[error("no supported system browser (Edge or Chrome) was found")]
    NoBrowserFound,

    /// The login flow was cancelled by the caller or the user closed the window.
    #[error("login session was cancelled")]
    Cancelled,

    /// The login flow timed out before session cookies appeared.
    #[error("login session timed out")]
    Timeout,

    /// A supplied URL was malformed or used a disallowed scheme.
    #[error("invalid URL: {0}")]
    InvalidUrl(String),
}
