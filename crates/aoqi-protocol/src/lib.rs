//! Shared strongly-typed protocol, data models, presets, Xt codec, battle replay
//! structures, and IPC message contracts for the pure-Rust Aoqi Legend suite.

pub mod battle;
pub mod daily;
pub mod ipc;
pub mod mypura_catalog;
pub mod presets;
pub mod queue;
pub mod ride;
pub mod xt;

pub use battle::*;
pub use daily::*;
pub use ipc::*;
pub use mypura_catalog::*;
pub use presets::*;
pub use queue::*;
pub use xt::*;

/// Process-wide static file cache used to share large immutable assets (e.g. Windows
/// `msyh.ttc` 18.8 MB CJK font) between `egui` (`FontData::from_static`) and Ruffle
/// (`FontFileData::new_shared`) with zero duplication.
pub fn load_shared_static_file(path: &std::path::Path) -> Option<&'static [u8]> {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};

    static CACHE: OnceLock<Mutex<HashMap<PathBuf, &'static [u8]>>> = OnceLock::new();
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let guard = map.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&slice) = guard.get(&key) {
            return Some(slice);
        }
    }
    let bytes = std::fs::read(&key).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&existing) = guard.get(&key) {
        return Some(existing);
    }
    let leaked: &'static [u8] = Box::leak(bytes.into_boxed_slice());
    guard.insert(key, leaked);
    Some(leaked)
}
