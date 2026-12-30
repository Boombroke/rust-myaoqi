//! Shared error types and crash-safe atomic file persistence helpers for
//! `aoqi-automation`.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use thiserror::Error;

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Unified error type returned by battle analysis, replay/formation storage,
/// daily/queue state machines, and checkpoint recovery.
#[derive(Debug, Error)]
pub enum AutomationError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization/deserialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid battle replay payload: {0}")]
    InvalidBattlePayload(String),
    #[error("invalid automation configuration: {0}")]
    InvalidConfig(String),
    #[error("resource not found: {0}")]
    NotFound(String),
    #[error("invalid state transition: {0}")]
    StateConflict(String),
    #[error("corrupt or incompatible checkpoint: {0}")]
    CheckpointCorrupt(String),
}

/// Atomically persist raw bytes to `path` by writing to a unique sibling
/// temporary file, flushing with `sync_all`, and renaming into place.
pub(crate) fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), AutomationError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(format!(".tmp.{}.{seq}", std::process::id()));
    let tmp_path = PathBuf::from(tmp_os);

    {
        let mut file = File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(AutomationError::Io(err));
    }

    Ok(())
}

/// Atomically serialize a `serde::Serialize` value as pretty UTF-8 JSON to `path`.
pub(crate) fn atomic_write_json<T: serde::Serialize>(
    path: &Path,
    value: &T,
) -> Result<(), AutomationError> {
    let payload = serde_json::to_vec_pretty(value)?;
    atomic_write_bytes(path, &payload)
}
