//! Error types for the local Aoqi asset cache.

use thiserror::Error;

/// Errors returned by [`crate::AssetCache`] operations.
#[derive(Debug, Error)]
pub enum CacheError {
    /// Underlying filesystem I/O failure.
    #[error("cache I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Failed to serialize or deserialize the cache index JSON.
    #[error("cache index JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Failed to decode a base64 payload passed to `indexeddb_store_base64`.
    #[error("invalid base64 payload: {0}")]
    InvalidBase64(#[from] base64::DecodeError),
}
