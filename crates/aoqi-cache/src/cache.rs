//! Bounded, thread-safe, content-addressed LRU local SWF/asset cache.
//!
//! Serves both direct HTTP/SWF caching (`AoqiNavigator`) and the official
//! `LoaderIndexedDB` compatibility API (`AoqiExternalInterface`) over a single
//! shared on-disk blob store (`dir/blobs/<sha256>.bin`) and index (`dir/index.json`).

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD as BASE64_STANDARD};
use base64::engine::DecodePaddingMode;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::CacheError;
use crate::url::{compute_info_v, div_aoqi_url};

const INDEX_FILE_NAME: &str = "index.json";
const BLOBS_DIR_NAME: &str = "blobs";
const INDEX_FORMAT_VERSION: u32 = 1;
const URL_KEY_PREFIX: &str = "url:";
const IDB_KEY_PREFIX: &str = "idb:";
const HEX_LUT: &[u8; 16] = b"0123456789abcdef";

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Snapshot of runtime cache performance and capacity statistics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    pub entry_count: usize,
    pub total_bytes: u64,
    pub max_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheEntry {
    sha256: String,
    size: u64,
    last_accessed_ms: u64,
    last_access_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    info_v: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct DiskIndex {
    #[serde(default = "default_index_version")]
    version: u32,
    #[serde(default)]
    next_seq: u64,
    #[serde(default)]
    entries: HashMap<String, CacheEntry>,
}

fn default_index_version() -> u32 {
    INDEX_FORMAT_VERSION
}

#[derive(Debug)]
struct CacheState {
    dir: PathBuf,
    blobs_dir: PathBuf,
    index_path: PathBuf,
    max_bytes: u64,
    total_bytes: u64,
    hits: u64,
    misses: u64,
    next_seq: u64,
    entries: HashMap<String, CacheEntry>,
    lru: BTreeMap<u64, String>,
    blob_refs: HashMap<String, usize>,
    dirty: bool,
    indexeddb_base_path: String,
    indexeddb_hot_map: HashMap<String, serde_json::Value>,
}

impl Drop for CacheState {
    fn drop(&mut self) {
        if self.dirty {
            let _ = self.persist_index();
        }
    }
}

/// Thread-safe, cloneable handle to a bounded LRU local SWF/asset cache.
///
/// Cloning an `AssetCache` shares the same underlying cache state, so both
/// `AoqiExternalInterface` and `AoqiNavigator` can safely read and write concurrently.
#[derive(Clone, Debug)]
pub struct AssetCache {
    inner: Arc<Mutex<CacheState>>,
    visuals: Arc<Mutex<VisualRules>>,
}

#[derive(Default, Debug)]
struct VisualRules {
    backpack_hd: bool,
    battle_scene: String,
    battle: HashMap<u32, u32>,
    icons: HashMap<u32, u32>,
    pairs: [[u32; 2]; 3],
}

// Concrete file families observed in the client cache. Preserve path, numeric
// revision and padding; resource IDs are independent across families.
const EXTRA_VISUALS: [&str; 3] = ["skin/a", "nicknamecard/view/nicknamecard", "battleeffect/effect"];
fn extra_asset(rest: &str) -> Option<(usize, u32, &str)> {
    let (k, file) = EXTRA_VISUALS.iter().enumerate()
        .find_map(|(k, prefix)| rest.strip_prefix(prefix).map(|file| (k, file)))?;
    let (id, revision) = file.strip_suffix(".swf")?.split_once('~')?;
    if id.is_empty() || (k == 0 && id.len() != 6) || revision.is_empty()
        || !id.bytes().chain(revision.bytes()).all(|b| b.is_ascii_digit()) { return None; }
    Some((k, id.parse().ok()?,revision))
}

impl VisualRules {
    // Restrict replacements to same-origin, same-version visual assets.
    fn candidate(&self, url: &str) -> Option<String> {
        let rest = url.strip_prefix("http://aoqi.100bt.com/play/")
            .or_else(|| url.strip_prefix("https://aoqi.100bt.com/play/"))?;
        if let Some((k, id, revision)) = extra_asset(rest) {
            let [src, dst] = self.pairs[k];
            if src == 0 || dst == 0 || src == dst || id != src { return None; }
            let base = url.strip_suffix(rest)?;
            let prefix = EXTRA_VISUALS[k];
            let width = if k == 0 { 6 } else { 1 };
            return Some(format!("{base}{prefix}{dst:0width$}~{revision}.swf"));
        }
        let (file, rules) = if let Some(file) = rest.strip_prefix("battleaction/action") {
            (file, &self.battle)
        } else {
            (rest.strip_prefix("peticon/split/tinypeticon")?, &self.icons)
        };
        let (id, version) = file.strip_suffix(".swf")?.split_once('~')?;
        if version.is_empty() || !version.bytes().all(|b| b.is_ascii_digit()) { return None; }
        let source = id.parse::<u32>().ok()?;
        let target = *rules.get(&source)?;
        if source == 0 || target == 0 || source == target { return None; }
        let prefix = url.strip_suffix(file)?;
        Some(format!("{prefix}{target}~{version}.swf"))
    }
}

impl AssetCache {
    pub fn set_scene_layers(&self, backpack_hd: bool, battle_scene: String) {
        let mut rules = self.visuals.lock().unwrap_or_else(|e| e.into_inner());
        rules.backpack_hd = backpack_hd;
        rules.battle_scene = battle_scene;
    }

    /// Keep the original SWF linkage id even when a bag rule chooses another poster.
    pub fn hd_poster_id(&self, face: u32) -> Option<u32> {
        let rules = self.visuals.lock().unwrap_or_else(|e| e.into_inner());
        rules.backpack_hd.then(|| rules.icons.get(&face).copied().unwrap_or(face))
    }

    pub fn battle_scene(&self) -> Option<String> {
        let rules = self.visuals.lock().unwrap_or_else(|e| e.into_inner());
        (!rules.battle_scene.is_empty()).then(|| rules.battle_scene.clone())
    }

    pub fn set_visual_rules(&self, battle: impl Iterator<Item=(u32,u32)>, icons: impl Iterator<Item=(u32,u32)>) {
        let mut rules = self.visuals.lock().unwrap_or_else(|e| e.into_inner());
        rules.battle = battle.collect();
        rules.icons = icons.collect();
    }

    pub fn set_local_visual_pairs(&self, pairs: [[u32; 2]; 3]) {
        self.visuals.lock().unwrap_or_else(|e| e.into_inner()).pairs = pairs;
    }

    /// The last official RideV2 module actually requested by this profile.
    /// Skip unrelated mini panels, local overrides and third-party origins.
    pub fn ride_module(&self) -> Option<Vec<u8>> {
        self.recent_game_module("ridev2/ridev2")
    }

    pub fn login_backdrop(&self) -> Option<Vec<u8>> {
        self.recent_game_module("loader_bg")
    }

    fn recent_game_module(&self, name: &str) -> Option<Vec<u8>> {
        let url = self.lock_state().entries.iter().filter_map(|(key, entry)| {
            let url = key.strip_prefix(URL_KEY_PREFIX)?;
            let rev = url.strip_prefix("https://aoqi.100bt.com/play/")
                .or_else(|| url.strip_prefix("http://aoqi.100bt.com/play/"))?
                .strip_prefix(name)?.strip_prefix('~')?.strip_suffix(".swf")?;
            (!rev.is_empty() && rev.bytes().all(|c| c.is_ascii_digit()))
                .then_some((entry.last_access_seq, url))
        }).max_by_key(|(seq, _)| *seq)?.1.to_owned();
        self.get_bytes(&url)
    }

    /// Only offer pairs actually present in the same origin and revision.
    pub fn visual_catalog(&self) -> [Vec<Vec<u32>>; 3] {
        let mut groups = BTreeMap::<(usize, bool, String), Vec<u32>>::new();
        for key in self.lock_state().entries.keys() {
            let Some(url) = key.strip_prefix(URL_KEY_PREFIX) else { continue };
            let Some(rest) = url.strip_prefix("http://aoqi.100bt.com/play/")
                .or_else(|| url.strip_prefix("https://aoqi.100bt.com/play/")) else { continue };
            if let Some((k, id, rev)) = extra_asset(rest) {
                groups.entry((k,url.starts_with("https:"),rev.into())).or_default().push(id);
            }
        }
        let mut result: [Vec<Vec<u32>>; 3] = Default::default();
        for ((k,_,_), mut ids) in groups {
            ids.sort_unstable();
            ids.dedup();
            if ids.len()>1 { result[k].push(ids); }
        }
        result
    }

    pub fn get_display_bytes(&self, url: &str) -> Option<Vec<u8>> {
        let candidate = self.visuals.lock().unwrap_or_else(|e| e.into_inner()).candidate(url);
        if let Some(other) = candidate {
            if let Some(data) = self.get_bytes(&other) {
                if data.len() >= 8 && matches!(&data[..3], b"FWS" | b"CWS" | b"ZWS") {
                    return Some(data);
                }
            }
        }
        self.get_bytes(url)
    }

    /// Opens (or creates) an `AssetCache` rooted at `dir` with the specified byte budget.
    ///
    /// On open, existing index metadata is verified against files in `dir/blobs/`,
    /// pruning missing or size-corrupted entries, removing orphaned blobs and stale
    /// temp files, enforcing `max_bytes`, and recalculating `total_bytes`.
    pub fn open(dir: PathBuf, max_bytes: u64) -> Result<Self, CacheError> {
        let blobs_dir = dir.join(BLOBS_DIR_NAME);
        let index_path = dir.join(INDEX_FILE_NAME);
        fs::create_dir_all(&blobs_dir)?;

        let mut needs_flush = false;
        let loaded = match fs::read(&index_path) {
            Ok(bytes) => match serde_json::from_slice::<DiskIndex>(&bytes) {
                Ok(idx) => idx,
                Err(_) => {
                    // Self-heal from corrupted/truncated index.json.
                    needs_flush = true;
                    DiskIndex {
                        version: INDEX_FORMAT_VERSION,
                        next_seq: 0,
                        entries: HashMap::new(),
                    }
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => DiskIndex {
                version: INDEX_FORMAT_VERSION,
                next_seq: 0,
                entries: HashMap::new(),
            },
            Err(e) => return Err(CacheError::Io(e)),
        };

        let mut next_seq = loaded.next_seq;
        let mut entries: HashMap<String, CacheEntry> = HashMap::with_capacity(loaded.entries.len());
        let mut lru: BTreeMap<u64, String> = BTreeMap::new();
        let mut blob_refs: HashMap<String, usize> = HashMap::new();
        let mut total_bytes: u64 = 0;

        // Validate every loaded entry against its on-disk blob file.
        let mut deferred_seq_fixes: Vec<(String, CacheEntry)> = Vec::new();
        for (key, entry) in loaded.entries {
            if !is_valid_sha256_hex(&entry.sha256) {
                needs_flush = true;
                continue;
            }
            let blob_path = blob_path(&blobs_dir, &entry.sha256);
            let meta = match fs::metadata(&blob_path) {
                Ok(m) if m.is_file() => m,
                _ => {
                    needs_flush = true;
                    continue;
                }
            };
            if meta.len() != entry.size {
                needs_flush = true;
                continue;
            }

            if entry.last_access_seq > next_seq {
                next_seq = entry.last_access_seq;
            }

            if entry.last_access_seq == 0 || lru.contains_key(&entry.last_access_seq) {
                // Defer assigning a fresh unique sequence until after max_seq is known.
                needs_flush = true;
                deferred_seq_fixes.push((key, entry));
            } else {
                total_bytes = total_bytes.saturating_add(entry.size);
                *blob_refs.entry(entry.sha256.clone()).or_insert(0) += 1;
                lru.insert(entry.last_access_seq, key.clone());
                entries.insert(key, entry);
            }
        }

        for (key, mut entry) in deferred_seq_fixes {
            next_seq = next_seq.saturating_add(1);
            entry.last_access_seq = next_seq;
            total_bytes = total_bytes.saturating_add(entry.size);
            *blob_refs.entry(entry.sha256.clone()).or_insert(0) += 1;
            lru.insert(entry.last_access_seq, key.clone());
            entries.insert(key, entry);
        }

        let mut state = CacheState {
            dir,
            blobs_dir,
            index_path,
            max_bytes,
            total_bytes,
            hits: 0,
            misses: 0,
            next_seq,
            entries,
            lru,
            blob_refs,
            dirty: false,
            indexeddb_base_path: String::new(),
            indexeddb_hot_map: HashMap::new(),
        };

        if state.evict_to_budget() > 0 {
            needs_flush = true;
        }

        // Sweep orphaned blobs and leftover temp files left behind by prior crashes.
        state.sweep_orphans();

        if needs_flush {
            state.persist_index()?;
        }

        Ok(Self {
            inner: Arc::new(Mutex::new(state)),
            visuals: Default::default(),
        })
    }

    /// Returns the root cache directory.
    pub fn dir(&self) -> PathBuf {
        self.lock_state().dir.clone()
    }

    /// Retrieves cached raw bytes for a direct HTTP/SWF URL.
    ///
    /// Updates the entry's LRU timestamp, increments `hits`/`misses`, verifies the
    /// SHA-256 checksum on read, and automatically evicts & removes corrupted blobs.
    pub fn get_bytes(&self, url: &str) -> Option<Vec<u8>> {
        let key = make_url_key(url);
        self.get_verified_bytes_lockfree(&key, None)
    }

    /// Stores raw bytes for a direct HTTP/SWF URL.
    ///
    /// Enforces `max_bytes` via LRU eviction of the oldest entries. Single blobs larger
    /// than 25% of `max_bytes` (or any blob when `max_bytes == 0`) are skipped without
    /// evicting unrelated entries.
    pub fn put_bytes(&self, url: &str, data: &[u8]) -> Result<(), CacheError> {
        let sha256 = sha256_hex(data);
        let key = make_url_key(url);
        let mut state = self.lock_state();
        state.insert_entry(key, data, sha256, None)
    }

    /// Configures the `LoaderIndexedDB` base URL path and `hotMap` version table.
    ///
    /// Mirrors `LoaderIndexedDB.prototype.init` in `tools/aoqi.js`.
    pub fn configure_indexeddb(
        &self,
        base_path: &str,
        hot_map: HashMap<String, serde_json::Value>,
    ) {
        let mut state = self.lock_state();
        state.indexeddb_base_path = base_path.to_string();
        state.indexeddb_hot_map = hot_map;
    }

    /// Loads a versioned asset via the official `LoaderIndexedDB` compatibility API.
    ///
    /// Parses `url_wv` using [`div_aoqi_url`], checks membership in `hot_map`, verifies
    /// `infoV == "{url_ver}_{hot_val}"`, verifies the binary blob's SHA-256 checksum,
    /// and returns its standard Base64 encoding on hit.
    pub fn indexeddb_load_base64(&self, url_wv: &str) -> Option<String> {
        let resolved = {
            let mut state = self.lock_state();
            let r = div_aoqi_url(url_wv, &state.indexeddb_base_path).and_then(
                |(r_path, url_ver)| {
                    let hot_val = state.indexeddb_hot_map.get(&r_path)?;
                    let info_v = compute_info_v(&url_ver, hot_val);
                    Some((make_idb_key(&r_path), info_v))
                },
            );
            if r.is_none() {
                state.misses = state.misses.saturating_add(1);
            }
            r
        }?;
        let bytes = self.get_verified_bytes_lockfree(&resolved.0, Some(&resolved.1))?;
        Some(BASE64_STANDARD.encode(&bytes))
    }

    /// Stores a Base64-encoded versioned asset via the official `LoaderIndexedDB` API.
    ///
    /// Decodes `base64_str` to compact raw bytes on disk (~33% smaller than storing
    /// Base64 strings in browser IndexedDB) and associates it with `infoV`.
    /// Silently succeeds as a no-op if `url_wv` does not match `div_aoqi_url` or its
    /// relative path is not present in `hot_map`, matching `aoqi.js`.
    pub fn indexeddb_store_base64(&self, url_wv: &str, base64_str: &str) -> Result<(), CacheError> {
        // Fast pre-check under lock so non-hotMap URLs skip base64 decoding altogether.
        let is_tracked = {
            let state = self.lock_state();
            div_aoqi_url(url_wv, &state.indexeddb_base_path)
                .is_some_and(|(r_path, _)| state.indexeddb_hot_map.contains_key(&r_path))
        };

        if !is_tracked {
            return Ok(());
        }

        // Decode base64 and hash outside the mutex.
        let decoded = decode_base64_payload(base64_str)?;
        let sha256 = sha256_hex(&decoded);

        // Re-validate against current base_path/hot_map under lock in case config changed.
        let mut state = self.lock_state();
        let resolved =
            div_aoqi_url(url_wv, &state.indexeddb_base_path).and_then(|(r_path, url_ver)| {
                let hot_val = state.indexeddb_hot_map.get(&r_path)?;
                let info_v = compute_info_v(&url_ver, hot_val);
                Some((make_idb_key(&r_path), info_v))
            });

        let Some((key, info_v)) = resolved else {
            return Ok(());
        };

        state.insert_entry(key, &decoded, sha256, Some(info_v))
    }

    /// Returns a snapshot of current cache statistics.
    pub fn stats(&self) -> CacheStats {
        let state = self.lock_state();
        CacheStats {
            hits: state.hits,
            misses: state.misses,
            entry_count: state.entries.len(),
            total_bytes: state.total_bytes,
            max_bytes: state.max_bytes,
        }
    }

    /// Updates the maximum byte capacity and immediately evicts excess LRU entries.
    pub fn set_max_bytes(&self, max_bytes: u64) {
        let mut state = self.lock_state();
        state.max_bytes = max_bytes;
        if state.evict_to_budget() > 0 {
            if state.persist_index().is_err() {
                state.dirty = true;
            }
        }
    }

    /// Removes all cached entries and blob files, preserving runtime IndexedDB config.
    pub fn clear(&self) -> Result<(), CacheError> {
        let mut state = self.lock_state();
        state.entries.clear();
        state.lru.clear();
        state.blob_refs.clear();
        state.total_bytes = 0;

        if state.blobs_dir.exists() {
            for entry in fs::read_dir(&state.blobs_dir)? {
                let entry = entry?;
                let path = entry.path();
                if path.is_file() {
                    let _ = fs::remove_file(path);
                }
            }
        } else {
            fs::create_dir_all(&state.blobs_dir)?;
        }

        state.persist_index()?;
        Ok(())
    }

    /// Explicitly persists the in-memory index metadata to `dir/index.json` atomically.
    pub fn flush_index(&self) -> Result<(), CacheError> {
        let mut state = self.lock_state();
        state.persist_index()
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, CacheState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reads and SHA-256-verifies a cached blob completely outside the global cache mutex
    /// so concurrent SWF/asset loads scale across all CPU cores with zero lock contention.
    fn get_verified_bytes_lockfree(
        &self,
        key: &str,
        expected_info_v: Option<&str>,
    ) -> Option<Vec<u8>> {
        let (sha256, expected_size, path) = {
            let mut state = self.lock_state();
            let Some(entry) = state.entries.get(key) else {
                state.misses = state.misses.saturating_add(1);
                return None;
            };
            let info_matches = match expected_info_v {
                Some(exp) => entry.info_v.as_deref() == Some(exp),
                None => true,
            };
            if !info_matches {
                state.misses = state.misses.saturating_add(1);
                return None;
            }
            let sha256 = entry.sha256.clone();
            let expected_size = entry.size;
            let path = blob_path(&state.blobs_dir, &sha256);
            (sha256, expected_size, path)
        };

        // Perform disk I/O + cryptographic checksum verification completely unlocked!
        let bytes = match fs::read(&path) {
            Ok(b) if b.len() as u64 == expected_size && sha256_hex(&b) == sha256 => Some(b),
            _ => None,
        };

        let mut state = self.lock_state();
        let Some(bytes) = bytes else {
            state.evict_corrupted_blob(&sha256);
            state.misses = state.misses.saturating_add(1);
            return None;
        };

        if let Some(old_seq) = state.entries.get(key).map(|e| e.last_access_seq) {
            state.lru.remove(&old_seq);
            state.next_seq = state.next_seq.saturating_add(1);
            let new_seq = state.next_seq;
            if let Some(entry) = state.entries.get_mut(key) {
                entry.last_access_seq = new_seq;
                entry.last_accessed_ms = now_unix_ms();
            }
            state.lru.insert(new_seq, key.to_string());
            state.dirty = true;
        }
        state.hits = state.hits.saturating_add(1);
        Some(bytes)
    }
}

impl CacheState {
    #[allow(dead_code)]
    fn get_verified_bytes(&mut self, key: &str, expected_info_v: Option<&str>) -> Option<Vec<u8>> {
        let (sha256, expected_size, old_seq, info_matches) = match self.entries.get(key) {
            Some(entry) => {
                let matches = match expected_info_v {
                    Some(exp) => entry.info_v.as_deref() == Some(exp),
                    None => true,
                };
                (
                    entry.sha256.clone(),
                    entry.size,
                    entry.last_access_seq,
                    matches,
                )
            }
            None => {
                self.misses = self.misses.saturating_add(1);
                return None;
            }
        };

        if !info_matches {
            self.misses = self.misses.saturating_add(1);
            return None;
        }

        let path = blob_path(&self.blobs_dir, &sha256);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(_) => {
                self.evict_corrupted_blob(&sha256);
                self.misses = self.misses.saturating_add(1);
                return None;
            }
        };

        if bytes.len() as u64 != expected_size || sha256_hex(&bytes) != sha256 {
            self.evict_corrupted_blob(&sha256);
            self.misses = self.misses.saturating_add(1);
            return None;
        }

        // Update LRU order in memory without paying a disk write on every read hit.
        self.lru.remove(&old_seq);
        self.next_seq = self.next_seq.saturating_add(1);
        let new_seq = self.next_seq;
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_access_seq = new_seq;
            entry.last_accessed_ms = now_unix_ms();
        }
        self.lru.insert(new_seq, key.to_string());
        self.dirty = true;
        self.hits = self.hits.saturating_add(1);

        Some(bytes)
    }

    fn insert_entry(
        &mut self,
        key: String,
        data: &[u8],
        new_sha256: String,
        info_v: Option<String>,
    ) -> Result<(), CacheError> {
        let new_size = data.len() as u64;
        let max_single_blob = self.max_bytes / 4;

        // Skip caching single blobs > 25% of max_bytes (or when max_bytes == 0).
        if self.max_bytes == 0 || new_size > max_single_blob {
            if let Some(old_sha) = self.remove_key_internal(&key) {
                self.delete_blob_if_unreferenced(&old_sha);
                self.persist_index()?;
            }
            return Ok(());
        }

        // Ensure blobs dir exists and write payload atomically before mutating index.
        if !self.blobs_dir.exists() {
            fs::create_dir_all(&self.blobs_dir)?;
        }
        let target_blob = blob_path(&self.blobs_dir, &new_sha256);
        atomic_write(&target_blob, data)?;

        let mut candidate_deletes: Vec<String> = Vec::new();

        // Replace existing entry for the same key first so its old bytes free budget.
        if let Some(old_sha) = self.remove_key_internal(&key) {
            candidate_deletes.push(old_sha);
        }

        // Evict oldest LRU entries until the new entry fits within max_bytes.
        while self.total_bytes.saturating_add(new_size) > self.max_bytes {
            let Some((_, oldest_key)) = self.lru.pop_first() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest_key) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.size);
                self.decrement_blob_ref(&evicted.sha256);
                candidate_deletes.push(evicted.sha256);
            }
        }

        // Insert the new entry and bump refcount before cleaning up unreferenced blobs.
        self.next_seq = self.next_seq.saturating_add(1);
        let seq = self.next_seq;
        let entry = CacheEntry {
            sha256: new_sha256.clone(),
            size: new_size,
            last_accessed_ms: now_unix_ms(),
            last_access_seq: seq,
            info_v,
        };
        *self.blob_refs.entry(new_sha256).or_insert(0) += 1;
        self.total_bytes = self.total_bytes.saturating_add(new_size);
        self.lru.insert(seq, key.clone());
        self.entries.insert(key, entry);

        for hash in candidate_deletes {
            self.delete_blob_if_unreferenced(&hash);
        }

        self.persist_index()?;
        Ok(())
    }

    fn evict_to_budget(&mut self) -> usize {
        let mut evicted_count = 0;
        while self.total_bytes > self.max_bytes {
            let Some((_, oldest_key)) = self.lru.pop_first() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest_key) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.size);
                self.decrement_blob_ref(&evicted.sha256);
                self.delete_blob_if_unreferenced(&evicted.sha256);
                evicted_count += 1;
            }
        }
        evicted_count
    }

    fn evict_corrupted_blob(&mut self, bad_sha256: &str) {
        let bad_keys: Vec<String> = self
            .entries
            .iter()
            .filter_map(|(k, v)| (v.sha256 == bad_sha256).then(|| k.clone()))
            .collect();

        for key in bad_keys {
            self.remove_key_internal(&key);
        }

        let _ = fs::remove_file(blob_path(&self.blobs_dir, bad_sha256));
        if self.persist_index().is_err() {
            self.dirty = true;
        }
    }

    fn remove_key_internal(&mut self, key: &str) -> Option<String> {
        let old = self.entries.remove(key)?;
        self.lru.remove(&old.last_access_seq);
        self.total_bytes = self.total_bytes.saturating_sub(old.size);
        self.decrement_blob_ref(&old.sha256);
        Some(old.sha256)
    }

    fn decrement_blob_ref(&mut self, sha256: &str) {
        if let Some(count) = self.blob_refs.get_mut(sha256) {
            if *count <= 1 {
                self.blob_refs.remove(sha256);
            } else {
                *count -= 1;
            }
        }
    }

    fn delete_blob_if_unreferenced(&self, sha256: &str) {
        if !self.blob_refs.contains_key(sha256) {
            let _ = fs::remove_file(blob_path(&self.blobs_dir, sha256));
        }
    }

    fn sweep_orphans(&self) {
        if let Ok(read_dir) = fs::read_dir(&self.blobs_dir) {
            for entry in read_dir.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name.ends_with(".tmp") {
                    let _ = fs::remove_file(&path);
                } else if let Some(stem) = name.strip_suffix(".bin") {
                    if !self.blob_refs.contains_key(stem) {
                        let _ = fs::remove_file(&path);
                    }
                }
            }
        }

        if let Ok(read_dir) = fs::read_dir(&self.dir) {
            for entry in read_dir.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if name.starts_with('.') && name.ends_with(".tmp") {
                        let _ = fs::remove_file(&path);
                    }
                }
            }
        }
    }

    fn persist_index(&mut self) -> Result<(), CacheError> {
        let disk = DiskIndex {
            version: INDEX_FORMAT_VERSION,
            next_seq: self.next_seq,
            entries: self.entries.clone(),
        };
        let encoded = serde_json::to_vec(&disk)?;
        if !self.dir.exists() {
            fs::create_dir_all(&self.dir)?;
        }
        atomic_write(&self.index_path, &encoded)?;
        self.dirty = false;
        Ok(())
    }
}

fn make_url_key(url: &str) -> String {
    let mut key = String::with_capacity(URL_KEY_PREFIX.len() + url.len());
    key.push_str(URL_KEY_PREFIX);
    key.push_str(url);
    key
}

fn make_idb_key(r_path: &str) -> String {
    let mut key = String::with_capacity(IDB_KEY_PREFIX.len() + r_path.len());
    key.push_str(IDB_KEY_PREFIX);
    key.push_str(r_path);
    key
}

fn blob_path(blobs_dir: &Path, sha256: &str) -> PathBuf {
    blobs_dir.join(format!("{sha256}.bin"))
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for &b in digest.as_slice() {
        out.push(HEX_LUT[(b >> 4) as usize] as char);
        out.push(HEX_LUT[(b & 0x0f) as usize] as char);
    }
    out
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn decode_base64_payload(base64_str: &str) -> Result<Vec<u8>, CacheError> {
    // ActionScript 3 `mx.utils.Base64Encoder` may insert `\r`/`\n` whitespace or emit
    // non-zero trailing padding bits; allow those while still rejecting invalid symbols.
    const TOLERANT_B64: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let cleaned: String = base64_str
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    Ok(TOLERANT_B64.decode(cleaned)?)
}

fn atomic_write(target: &Path, data: &[u8]) -> Result<(), CacheError> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("cache");
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp_path)?;
        file.write_all(data)?;
        file.flush()?;
        drop(file);
        fs::rename(&tmp_path, target)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(CacheError::Io(err));
    }

    Ok(())
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod visual_tests {
    use super::*;
    #[test]
    fn visual_lookup_is_opt_in_versioned_and_never_overwrites_source() {
        let dir = std::env::temp_dir().join(format!("aoqi-cosmetics-{}",std::process::id()));
        let cache = AssetCache::open(dir.clone(), 1024 * 1024).unwrap();
        let source = "http://aoqi.100bt.com/play/battleaction/action7219~2000.swf";
        let target = source.replace("7219", "7215");
        let icon = "http://aoqi.100bt.com/play/peticon/split/tinypeticon7219~2000.swf";
        cache.put_bytes(source, b"original").unwrap();
        cache.put_bytes(&target, b"CWS\x0a\x08\0\0\0").unwrap();
        assert_eq!(cache.get_display_bytes(source).unwrap(), b"original");
        cache.set_visual_rules([(7219,7215)].into_iter(), [(7219,7000)].into_iter());
        assert_eq!(cache.clone().get_display_bytes(source), cache.get_bytes(&target));
        assert_eq!(cache.get_bytes(source).unwrap(), b"original");
        assert_eq!(cache.get_display_bytes(icon), None);
        assert_eq!(cache.get_display_bytes(&source.replace("2000","2001")), None);
        cache.put_bytes(&icon.replace("7219","7000"), b"FWS\x0b\x08\0\0\0").unwrap();
        assert_eq!(cache.get_display_bytes(icon).unwrap()[0], b'F');
        cache.put_bytes(&target, b"invalid data").unwrap();
        assert_eq!(cache.get_display_bytes(source).unwrap(), b"original");
        drop(cache);
        fs::remove_dir_all(dir).unwrap();
    }
}
