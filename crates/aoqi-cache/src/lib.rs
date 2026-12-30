//! High-performance, bounded LRU local SWF/asset cache for Aoqi Legend.
//!
//! Provides both:
//! - Direct HTTP/SWF byte caching (`get_bytes` / `put_bytes`) for `AoqiNavigator`, and
//! - An official `LoaderIndexedDB`-compatible API (`configure_indexeddb`,
//!   `indexeddb_load_base64`, `indexeddb_store_base64`) backed by compact binary blobs
//!   on disk (~33% smaller than Base64 storage in browser IndexedDB).

pub mod cache;
pub mod error;
pub mod url;

pub use cache::{AssetCache, CacheStats};
pub use error::CacheError;
pub use url::div_aoqi_url;

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
    use base64::Engine as _;
    use serde_json::json;

    use super::*;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(1);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "aoqi_cache_test_{label}_{}_{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp test dir");
            Self { path }
        }

        fn path(&self) -> PathBuf {
            self.path.clone()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn test_div_aoqi_url_absolute_and_relative() {
        let base = "http://aoqi.100bt.com/play/";

        assert_eq!(
            div_aoqi_url("http://aoqi.100bt.com/play/common~20260618.swf", base),
            Some(("common.swf".into(), "20260618".into()))
        );
        assert_eq!(
            div_aoqi_url("http://aoqi.100bt.com/play/ui/login~20260618.swf", base),
            Some(("ui/login.swf".into(), "20260618".into()))
        );
        assert_eq!(
            div_aoqi_url("ui/login~20260618.swf", base),
            Some(("ui/login.swf".into(), "20260618".into()))
        );
        assert_eq!(
            div_aoqi_url("res/pet/99~42.swf?k=1", ""),
            Some(("res/pet/99.swf?k=1".into(), "42".into()))
        );
    }

    #[test]
    fn test_div_aoqi_url_invalid_patterns() {
        let base = "http://aoqi.100bt.com/play/";
        assert_eq!(
            div_aoqi_url("http://aoqi.100bt.com/play/common.swf", base),
            None
        );
        assert_eq!(
            div_aoqi_url("http://aoqi.100bt.com/play/common~abc.swf", base),
            None
        );
        assert_eq!(div_aoqi_url("~20260618.swf", base), None);
        assert_eq!(div_aoqi_url("common~20260618", base), None);
        assert_eq!(div_aoqi_url("", base), None);
    }

    #[test]
    fn test_put_and_get_bytes_roundtrip_and_stats() {
        let tmp = TempDir::new("put_get");
        let cache = AssetCache::open(tmp.path(), 4096).unwrap();

        assert_eq!(cache.get_bytes("http://aoqi.100bt.com/a.swf"), None);
        assert_eq!(cache.stats().misses, 1);
        assert_eq!(cache.stats().hits, 0);

        let payload = b"CWS\x0a\x10\x00\x00\x00aoqi-swf-payload";
        cache
            .put_bytes("http://aoqi.100bt.com/a.swf", payload)
            .unwrap();

        let got = cache.get_bytes("http://aoqi.100bt.com/a.swf");
        assert_eq!(got.as_deref(), Some(payload.as_slice()));

        let stats = cache.stats();
        assert_eq!(stats.hits, 1);
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.entry_count, 1);
        assert_eq!(stats.total_bytes, payload.len() as u64);
        assert_eq!(stats.max_bytes, 4096);
    }

    #[test]
    fn test_put_bytes_skips_blobs_exceeding_25_percent_budget() {
        let tmp = TempDir::new("cap_25pct");
        let cache = AssetCache::open(tmp.path(), 100).unwrap();

        // 25 bytes is exactly 25% of 100 -> allowed.
        let ok_blob = vec![0x11u8; 25];
        cache.put_bytes("http://aoqi.100bt.com/ok.swf", &ok_blob).unwrap();
        assert_eq!(cache.get_bytes("http://aoqi.100bt.com/ok.swf"), Some(ok_blob));

        // 26 bytes exceeds 25% of 100 -> skipped, and existing entry stays intact.
        let too_big = vec![0x22u8; 26];
        cache
            .put_bytes("http://aoqi.100bt.com/big.swf", &too_big)
            .unwrap();
        assert_eq!(cache.get_bytes("http://aoqi.100bt.com/big.swf"), None);
        assert!(cache.get_bytes("http://aoqi.100bt.com/ok.swf").is_some());
        assert_eq!(cache.stats().entry_count, 1);
        assert_eq!(cache.stats().total_bytes, 25);
    }

    #[test]
    fn test_lru_eviction_under_tight_budget() {
        let tmp = TempDir::new("lru");
        // Budget = 100 bytes; max single blob = 25 bytes.
        // Insert 4 distinct 25-byte entries (total 100), touch entry 0 so entry 1 becomes
        // oldest, then insert entry 4 (25 bytes) -> entry 1 must be evicted while 0 survives.
        let cache = AssetCache::open(tmp.path(), 100).unwrap();

        for i in 0u8..4 {
            let data = vec![i + 1; 25];
            cache
                .put_bytes(&format!("http://aoqi.100bt.com/{i}.swf"), &data)
                .unwrap();
        }
        assert_eq!(cache.stats().entry_count, 4);
        assert_eq!(cache.stats().total_bytes, 100);

        // Touch 0.swf -> LRU order from oldest to newest is now: 1, 2, 3, 0.
        assert_eq!(
            cache.get_bytes("http://aoqi.100bt.com/0.swf"),
            Some(vec![1u8; 25])
        );

        // Insert 4.swf -> evicts 1.swf.
        cache
            .put_bytes("http://aoqi.100bt.com/4.swf", &vec![5u8; 25])
            .unwrap();

        assert_eq!(cache.stats().entry_count, 4);
        assert_eq!(cache.stats().total_bytes, 100);
        assert_eq!(cache.get_bytes("http://aoqi.100bt.com/1.swf"), None);
        assert!(cache.get_bytes("http://aoqi.100bt.com/0.swf").is_some());
        assert!(cache.get_bytes("http://aoqi.100bt.com/2.swf").is_some());
        assert!(cache.get_bytes("http://aoqi.100bt.com/3.swf").is_some());
        assert!(cache.get_bytes("http://aoqi.100bt.com/4.swf").is_some());
    }

    #[test]
    fn test_set_max_bytes_evicts_excess_immediately() {
        let tmp = TempDir::new("shrink");
        let cache = AssetCache::open(tmp.path(), 200).unwrap();

        for i in 0u8..4 {
            cache
                .put_bytes(&format!("http://aoqi.100bt.com/{i}.swf"), &vec![i + 10; 40])
                .unwrap();
        }
        assert_eq!(cache.stats().total_bytes, 160);

        // Touch 0 so oldest entries are 1 and 2.
        assert!(cache.get_bytes("http://aoqi.100bt.com/0.swf").is_some());

        cache.set_max_bytes(80);
        let stats = cache.stats();
        assert_eq!(stats.max_bytes, 80);
        assert_eq!(stats.total_bytes, 80);
        assert_eq!(stats.entry_count, 2);

        // 1 and 2 were evicted; 3 and 0 remain.
        assert_eq!(cache.get_bytes("http://aoqi.100bt.com/1.swf"), None);
        assert_eq!(cache.get_bytes("http://aoqi.100bt.com/2.swf"), None);
        assert!(cache.get_bytes("http://aoqi.100bt.com/3.swf").is_some());
        assert!(cache.get_bytes("http://aoqi.100bt.com/0.swf").is_some());
    }

    #[test]
    fn test_indexeddb_store_and_load_roundtrip_and_compact_disk_storage() {
        let tmp = TempDir::new("idb_roundtrip");
        let cache = AssetCache::open(tmp.path(), 64 * 1024).unwrap();

        let mut hot_map = HashMap::new();
        hot_map.insert("common.swf".to_string(), json!(3));
        hot_map.insert("ui/login.swf".to_string(), json!("v9"));
        cache.configure_indexeddb("http://aoqi.100bt.com/play/", hot_map);

        let raw_bytes: Vec<u8> = (0..300u32).map(|i| (i * 31 % 256) as u8).collect();
        let b64 = BASE64_STANDARD.encode(&raw_bytes);
        let url_wv = "http://aoqi.100bt.com/play/common~20260618.swf";

        cache.indexeddb_store_base64(url_wv, &b64).unwrap();

        // Disk storage must hold compact raw bytes (~33% smaller than base64).
        assert_eq!(cache.stats().total_bytes, raw_bytes.len() as u64);
        assert!(cache.stats().total_bytes < b64.len() as u64);

        // Round-trip returns exact Base64 payload.
        assert_eq!(cache.indexeddb_load_base64(url_wv), Some(b64));

        // Relative URL with multiline AS3 Base64 also round-trips cleanly.
        let login_raw = b"FWS\x09login-swf-bytes-0123456789";
        let login_b64 = BASE64_STANDARD.encode(login_raw);
        let wrapped_b64 = format!("{}\r\n{}", &login_b64[..12], &login_b64[12..]);
        cache
            .indexeddb_store_base64("ui/login~20260618.swf", &wrapped_b64)
            .unwrap();
        assert_eq!(
            cache.indexeddb_load_base64("http://aoqi.100bt.com/play/ui/login~20260618.swf"),
            Some(login_b64)
        );
    }

    #[test]
    fn test_indexeddb_hot_map_and_url_version_invalidation() {
        let tmp = TempDir::new("idb_invalidation");
        let cache = AssetCache::open(tmp.path(), 64 * 1024).unwrap();

        let base = "http://aoqi.100bt.com/play/";
        let mut hot_map_v1 = HashMap::new();
        hot_map_v1.insert("common.swf".to_string(), json!(1));
        cache.configure_indexeddb(base, hot_map_v1);

        let data_v1 = BASE64_STANDARD.encode(b"version-1-bytes");
        cache
            .indexeddb_store_base64("http://aoqi.100bt.com/play/common~20260618.swf", &data_v1)
            .unwrap();

        // Exact version + hot_map matches.
        assert_eq!(
            cache.indexeddb_load_base64("http://aoqi.100bt.com/play/common~20260618.swf"),
            Some(data_v1.clone())
        );

        // Different URL version -> infoV mismatch ("20260619_1" != "20260618_1") -> miss.
        assert_eq!(
            cache.indexeddb_load_base64("http://aoqi.100bt.com/play/common~20260619.swf"),
            None
        );

        // Unlisted asset not in hot_map -> ignored on store and miss on load.
        cache
            .indexeddb_store_base64("http://aoqi.100bt.com/play/unlisted~20260618.swf", &data_v1)
            .unwrap();
        assert_eq!(
            cache.indexeddb_load_base64("http://aoqi.100bt.com/play/unlisted~20260618.swf"),
            None
        );
        assert_eq!(cache.stats().entry_count, 1);

        // Update hot_map value for common.swf from 1 -> 2 -> invalidates previous entry.
        let mut hot_map_v2 = HashMap::new();
        hot_map_v2.insert("common.swf".to_string(), json!(2));
        cache.configure_indexeddb(base, hot_map_v2);

        assert_eq!(
            cache.indexeddb_load_base64("http://aoqi.100bt.com/play/common~20260618.swf"),
            None
        );

        // Storing under new hot_map overwrites the entry cleanly.
        let data_v2 = BASE64_STANDARD.encode(b"version-2-bytes-updated");
        cache
            .indexeddb_store_base64("http://aoqi.100bt.com/play/common~20260618.swf", &data_v2)
            .unwrap();
        assert_eq!(
            cache.indexeddb_load_base64("http://aoqi.100bt.com/play/common~20260618.swf"),
            Some(data_v2)
        );
        assert_eq!(cache.stats().entry_count, 1);
    }

    #[test]
    fn test_indexeddb_invalid_base64_returns_error() {
        let tmp = TempDir::new("idb_bad_b64");
        let cache = AssetCache::open(tmp.path(), 64 * 1024).unwrap();

        let mut hot_map = HashMap::new();
        hot_map.insert("common.swf".to_string(), json!("1"));
        cache.configure_indexeddb("http://aoqi.100bt.com/play/", hot_map);

        let err = cache
            .indexeddb_store_base64(
                "http://aoqi.100bt.com/play/common~20260618.swf",
                "!!!not-valid-base64!!!",
            )
            .unwrap_err();
        assert!(matches!(err, CacheError::InvalidBase64(_)));
        assert_eq!(cache.stats().entry_count, 0);
    }

    #[test]
    fn test_corrupted_blob_detection_and_self_healing() {
        let tmp = TempDir::new("corrupt_blob");
        let cache = AssetCache::open(tmp.path(), 64 * 1024).unwrap();

        let url = "http://aoqi.100bt.com/play/corrupt_me.swf";
        let payload = b"original-valid-swf-bytes-123456";
        cache.put_bytes(url, payload).unwrap();
        assert_eq!(cache.stats().entry_count, 1);

        // Tamper with the blob on disk keeping the exact same length (bit flip).
        let blobs_dir = tmp.path().join("blobs");
        let blob_file = fs::read_dir(&blobs_dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let mut tampered = fs::read(&blob_file).unwrap();
        tampered[0] ^= 0xFF;
        fs::write(&blob_file, &tampered).unwrap();

        // Reading must detect SHA-256 mismatch, auto-evict, remove bad blob, and return None.
        assert_eq!(cache.get_bytes(url), None);
        assert_eq!(cache.stats().entry_count, 0);
        assert_eq!(cache.stats().total_bytes, 0);
        assert!(!blob_file.exists());

        // Cache remains healthy and can store the URL again.
        cache.put_bytes(url, payload).unwrap();
        assert_eq!(cache.get_bytes(url).as_deref(), Some(payload.as_slice()));
    }

    #[test]
    fn test_persistence_across_reopen_and_stale_entry_pruning() {
        let tmp = TempDir::new("persist");
        let base = "http://aoqi.100bt.com/play/";

        {
            let cache = AssetCache::open(tmp.path(), 64 * 1024).unwrap();
            cache
                .put_bytes("http://aoqi.100bt.com/play/keep.swf", b"keep-me-payload")
                .unwrap();
            cache
                .put_bytes("http://aoqi.100bt.com/play/vanish.swf", b"will-be-deleted")
                .unwrap();

            let mut hot_map = HashMap::new();
            hot_map.insert("common.swf".to_string(), json!(7));
            cache.configure_indexeddb(base, hot_map);
            cache
                .indexeddb_store_base64(
                    "http://aoqi.100bt.com/play/common~20260618.swf",
                    &BASE64_STANDARD.encode(b"idb-persisted-swf"),
                )
                .unwrap();
            cache.flush_index().unwrap();
        }

        // Delete one blob on disk and drop an orphan blob file before reopening.
        let blobs_dir = tmp.path().join("blobs");
        for entry in fs::read_dir(&blobs_dir).unwrap() {
            let path = entry.unwrap().path();
            if fs::read(&path).unwrap() == b"will-be-deleted" {
                fs::remove_file(&path).unwrap();
            }
        }
        let orphan_path = blobs_dir.join(
            "0000000000000000000000000000000000000000000000000000000000000000.bin",
        );
        fs::write(&orphan_path, b"orphan").unwrap();

        let reopened = AssetCache::open(tmp.path(), 64 * 1024).unwrap();
        // Stale entry pruned & orphan removed; 2 valid entries remain.
        assert_eq!(reopened.stats().entry_count, 2);
        assert_eq!(
            reopened.stats().total_bytes,
            (b"keep-me-payload".len() + b"idb-persisted-swf".len()) as u64
        );
        assert!(!orphan_path.exists());

        assert_eq!(
            reopened.get_bytes("http://aoqi.100bt.com/play/keep.swf"),
            Some(b"keep-me-payload".to_vec())
        );
        assert_eq!(
            reopened.get_bytes("http://aoqi.100bt.com/play/vanish.swf"),
            None
        );

        let mut hot_map = HashMap::new();
        hot_map.insert("common.swf".to_string(), json!(7));
        reopened.configure_indexeddb(base, hot_map);
        assert_eq!(
            reopened.indexeddb_load_base64("http://aoqi.100bt.com/play/common~20260618.swf"),
            Some(BASE64_STANDARD.encode(b"idb-persisted-swf"))
        );
    }

    #[test]
    fn test_clear_empties_entries_and_disk_blobs_preserving_config() {
        let tmp = TempDir::new("clear");
        let cache = AssetCache::open(tmp.path(), 64 * 1024).unwrap();

        let mut hot_map = HashMap::new();
        hot_map.insert("common.swf".to_string(), json!(5));
        cache.configure_indexeddb("http://aoqi.100bt.com/play/", hot_map);

        cache
            .put_bytes("http://aoqi.100bt.com/play/a.swf", b"payload-a")
            .unwrap();
        cache
            .indexeddb_store_base64(
                "http://aoqi.100bt.com/play/common~20260618.swf",
                &BASE64_STANDARD.encode(b"payload-idb"),
            )
            .unwrap();
        assert_eq!(cache.stats().entry_count, 2);

        cache.clear().unwrap();
        assert_eq!(cache.stats().entry_count, 0);
        assert_eq!(cache.stats().total_bytes, 0);
        assert_eq!(cache.get_bytes("http://aoqi.100bt.com/play/a.swf"), None);
        assert_eq!(
            cache.indexeddb_load_base64("http://aoqi.100bt.com/play/common~20260618.swf"),
            None
        );

        let remaining_blobs: Vec<_> = fs::read_dir(tmp.path().join("blobs"))
            .unwrap()
            .collect();
        assert!(remaining_blobs.is_empty());

        // IndexedDB config still works after clear().
        let b64 = BASE64_STANDARD.encode(b"fresh-after-clear");
        cache
            .indexeddb_store_base64("http://aoqi.100bt.com/play/common~20260618.swf", &b64)
            .unwrap();
        assert_eq!(
            cache.indexeddb_load_base64("http://aoqi.100bt.com/play/common~20260618.swf"),
            Some(b64)
        );
    }

    #[test]
    fn test_shared_content_blob_survives_single_key_eviction() {
        let tmp = TempDir::new("shared_blob");
        // Budget = 80 bytes, max single blob = 20 bytes.
        let cache = AssetCache::open(tmp.path(), 80).unwrap();

        let identical = vec![0x5Au8; 20];
        cache.put_bytes("u1", &identical).unwrap();
        cache.put_bytes("u2", &identical).unwrap();
        cache.put_bytes("u3", &vec![0x11u8; 20]).unwrap();
        cache.put_bytes("u4", &vec![0x22u8; 20]).unwrap();

        // Insert u5 -> evicts u1, which shared its blob hash with u2.
        // u2 MUST still read cleanly because the shared blob is still referenced!
        cache.put_bytes("u5", &vec![0x33u8; 20]).unwrap();

        assert_eq!(cache.get_bytes("u1"), None);
        assert_eq!(cache.get_bytes("u2"), Some(identical));
    }

    #[test]
    fn test_corrupted_index_json_recovers_cleanly_on_open() {
        let tmp = TempDir::new("corrupt_index");
        fs::write(tmp.path().join("index.json"), b"{not valid json!!!").unwrap();

        let cache = AssetCache::open(tmp.path(), 4096).unwrap();
        assert_eq!(cache.stats().entry_count, 0);
        assert_eq!(cache.stats().total_bytes, 0);

        cache.put_bytes("http://aoqi.100bt.com/x.swf", b"works").unwrap();
        assert_eq!(
            cache.get_bytes("http://aoqi.100bt.com/x.swf"),
            Some(b"works".to_vec())
        );
    }

    #[test]
    fn test_concurrent_shared_handle_access() {
        let tmp = TempDir::new("concurrent");
        let cache = AssetCache::open(tmp.path(), 256 * 1024).unwrap();

        let mut hot_map = HashMap::new();
        for i in 0..8 {
            hot_map.insert(format!("mod{i}.swf"), json!(1));
        }
        cache.configure_indexeddb("http://aoqi.100bt.com/play/", hot_map);

        let mut handles = Vec::new();
        for t in 0..4usize {
            let c = cache.clone();
            handles.push(thread::spawn(move || {
                for i in 0..8usize {
                    let url = format!("http://aoqi.100bt.com/play/raw_{t}_{i}.swf");
                    let data = format!("thread-{t}-item-{i}-payload").into_bytes();
                    c.put_bytes(&url, &data).unwrap();
                    assert_eq!(c.get_bytes(&url), Some(data));

                    let idb_url = format!("http://aoqi.100bt.com/play/mod{i}~20260618.swf");
                    let b64 = BASE64_STANDARD.encode(format!("idb-{i}"));
                    c.indexeddb_store_base64(&idb_url, &b64).unwrap();
                    assert_eq!(c.indexeddb_load_base64(&idb_url), Some(b64));
                }
            }));
        }

        for h in handles {
            h.join().expect("worker thread panicked");
        }

        let stats = cache.stats();
        assert_eq!(stats.entry_count, 4 * 8 + 8);
        assert!(stats.hits >= 64);
    }

    #[test]
    fn test_put_bytes_overwrite_replaces_in_place_and_oversize_evicts_stale() {
        let tmp = TempDir::new("overwrite");
        // Budget = 80 bytes; max single blob = 20 bytes.
        let cache = AssetCache::open(tmp.path(), 80).unwrap();

        cache.put_bytes("u1", &vec![1u8; 20]).unwrap();
        cache.put_bytes("u2", &vec![2u8; 20]).unwrap();
        cache.put_bytes("u3", &vec![3u8; 20]).unwrap();
        cache.put_bytes("u4", &vec![4u8; 20]).unwrap();

        // Overwriting u1 with a new 20-byte blob must not evict u2/u3/u4.
        let updated = vec![9u8; 20];
        cache.put_bytes("u1", &updated).unwrap();
        assert_eq!(cache.stats().entry_count, 4);
        assert_eq!(cache.stats().total_bytes, 80);
        assert_eq!(cache.get_bytes("u1"), Some(updated));
        assert!(cache.get_bytes("u2").is_some());
        assert!(cache.get_bytes("u3").is_some());
        assert!(cache.get_bytes("u4").is_some());

        // Overwriting u1 with a >25% blob (21 bytes) must evict stale u1 so old bytes are not served.
        cache.put_bytes("u1", &vec![7u8; 21]).unwrap();
        assert_eq!(cache.get_bytes("u1"), None);
        assert_eq!(cache.stats().entry_count, 3);
        assert_eq!(cache.stats().total_bytes, 60);
    }

    #[test]
    fn test_reopen_with_smaller_budget_and_truncated_blob_pruning() {
        let tmp = TempDir::new("reopen_shrink");
        {
            let cache = AssetCache::open(tmp.path(), 200).unwrap();
            for i in 0u8..4 {
                cache
                    .put_bytes(&format!("item-{i}"), &vec![i + 1; 40])
                    .unwrap();
            }
            // Touch item-0 so LRU order from oldest to newest is 1, 2, 3, 0.
            // Drop without explicit flush_index() to also verify Drop flushes dirty LRU state.
            assert!(cache.get_bytes("item-0").is_some());
        }

        // Truncate item-3's blob on disk so open() detects the size mismatch and prunes it.
        let blobs_dir = tmp.path().join("blobs");
        for entry in fs::read_dir(&blobs_dir).unwrap() {
            let path = entry.unwrap().path();
            if fs::read(&path).unwrap() == vec![4u8; 40] {
                fs::write(&path, b"short").unwrap();
            }
        }

        // Remaining valid entries are item-1 (40), item-2 (40), item-0 (40) = 120 bytes.
        // Reopening with max_bytes = 80 must evict the oldest (item-1), keeping item-2 and item-0.
        let reopened = AssetCache::open(tmp.path(), 80).unwrap();
        assert_eq!(reopened.stats().entry_count, 2);
        assert_eq!(reopened.stats().total_bytes, 80);
        assert_eq!(reopened.get_bytes("item-3"), None);
        assert_eq!(reopened.get_bytes("item-1"), None);
        assert_eq!(reopened.get_bytes("item-2"), Some(vec![3u8; 40]));
        assert_eq!(reopened.get_bytes("item-0"), Some(vec![1u8; 40]));
    }

    #[test]
    fn test_indexeddb_hot_map_json_value_types_and_empty_payload() {
        let tmp = TempDir::new("idb_types");
        let cache = AssetCache::open(tmp.path(), 64 * 1024).unwrap();

        let mut hot_map = HashMap::new();
        hot_map.insert("num.swf".to_string(), json!(42));
        hot_map.insert("flag.swf".to_string(), json!(true));
        hot_map.insert("nil.swf".to_string(), json!(null));
        hot_map.insert("empty.swf".to_string(), json!("v0"));
        cache.configure_indexeddb("http://aoqi.100bt.com/play/", hot_map);

        let b64_num = BASE64_STANDARD.encode(b"num-data");
        let b64_flag = BASE64_STANDARD.encode(b"flag-data");
        let b64_nil = BASE64_STANDARD.encode(b"nil-data");

        cache
            .indexeddb_store_base64("http://aoqi.100bt.com/play/num~100.swf", &b64_num)
            .unwrap();
        cache
            .indexeddb_store_base64("http://aoqi.100bt.com/play/flag~100.swf", &b64_flag)
            .unwrap();
        cache
            .indexeddb_store_base64("http://aoqi.100bt.com/play/nil~100.swf", &b64_nil)
            .unwrap();
        cache
            .indexeddb_store_base64("http://aoqi.100bt.com/play/empty~100.swf", "")
            .unwrap();

        assert_eq!(
            cache.indexeddb_load_base64("http://aoqi.100bt.com/play/num~100.swf"),
            Some(b64_num.clone())
        );
        assert_eq!(
            cache.indexeddb_load_base64("http://aoqi.100bt.com/play/flag~100.swf"),
            Some(b64_flag)
        );
        assert_eq!(
            cache.indexeddb_load_base64("http://aoqi.100bt.com/play/nil~100.swf"),
            Some(b64_nil)
        );
        assert_eq!(
            cache.indexeddb_load_base64("http://aoqi.100bt.com/play/empty~100.swf"),
            Some(String::new())
        );

        // Switching hotMap numeric 42 -> string "42" matches JS `urlVer + "_" + hotVal` identically.
        let mut hot_map_str = HashMap::new();
        hot_map_str.insert("num.swf".to_string(), json!("42"));
        cache.configure_indexeddb("http://aoqi.100bt.com/play/", hot_map_str);
        assert_eq!(
            cache.indexeddb_load_base64("http://aoqi.100bt.com/play/num~100.swf"),
            Some(b64_num)
        );
    }
}
