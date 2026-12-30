use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Returns `<path>.1` preserving full OS path semantics.
pub(crate) fn backup_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".1");
    PathBuf::from(os)
}

/// Unconditionally moves `path` to `<path>.1`, replacing any existing `.1` backup.
/// Caller must ensure no open handles remain to `path` (required on Windows).
pub(crate) fn rotate_file(path: &Path) -> io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let backup = backup_path(path);
    if backup.exists() {
        let _ = fs::remove_file(&backup);
    }
    fs::rename(path, backup)
}

/// Moves `path` to `<path>.1` if its current byte length strictly exceeds `max_bytes`.
/// Returns `Ok(true)` if rotation occurred.
pub(crate) fn rotate_if_needed(path: &Path, max_bytes: u64) -> io::Result<bool> {
    let too_big = match fs::metadata(path) {
        Ok(meta) => meta.len() > max_bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => false,
        Err(err) => return Err(err),
    };
    if !too_big {
        return Ok(false);
    }
    rotate_file(path)?;
    Ok(true)
}
