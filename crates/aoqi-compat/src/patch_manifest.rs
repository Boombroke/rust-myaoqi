//! Clean-room SHA-256 verified SWF/module compatibility patch manifest framework.
//!
//! Loads `patches/manifest.json`, verifies both the target SWF URL glob and the
//! exact upstream source SHA-256 before ever allowing a local compatibility
//! override, and automatically degrades to disabled (`HashMismatchDegraded`)
//! whenever a game update changes the upstream SWF hash.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

const HEX_LUT: &[u8; 16] = b"0123456789abcdef";

/// Errors returned while loading or validating a [`PatchManifest`].
#[derive(Debug, Error)]
pub enum PatchManifestError {
    #[error("failed to read patch manifest {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse patch manifest JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid patch entry '{id}': {reason}")]
    InvalidEntry { id: String, reason: String },
}

fn default_true() -> bool {
    true
}

fn default_schema_version() -> u32 {
    1
}

/// A single clean-room SWF/module compatibility override declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchEntry {
    pub id: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// URL glob pattern (`*` matches any sequence, `?` matches any single character).
    pub url_glob: String,
    /// Lowercase 64-hex SHA-256 digest of the upstream SWF bytes this patch targets.
    pub expected_source_sha256: String,
    /// Relative path to the replacement SWF/module inside the manifest directory.
    pub override_file: String,
    /// Optional 64-hex SHA-256 digest of the override file itself for integrity checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_override_sha256: Option<String>,
}

/// Verification outcome for a URL + upstream SWF payload against a [`PatchManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PatchVerifyStatus {
    /// Target URL and source SHA-256 matched, and override file passed verification.
    Verified {
        entry_id: String,
        override_path: PathBuf,
        source_sha256: String,
        override_sha256: String,
    },
    /// Target URL matched, but upstream SHA-256 differed (e.g., game updated).
    /// Patch is safely auto-disabled and original upstream bytes must be used.
    HashMismatchDegraded {
        entry_id: String,
        expected_sha256: String,
        actual_sha256: String,
    },
    /// Target URL and source SHA-256 matched, but the override file is missing,
    /// unsafe (path traversal), unreadable, or failed its integrity digest.
    Missing {
        entry_id: String,
        override_path: PathBuf,
        reason: String,
    },
    /// No enabled manifest entry matched the requested URL.
    NoMatch,
}

impl PatchVerifyStatus {
    pub fn is_verified(&self) -> bool {
        matches!(self, Self::Verified { .. })
    }

    pub fn is_degraded(&self) -> bool {
        matches!(self, Self::HashMismatchDegraded { .. })
    }

    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Missing { .. })
    }
}

/// Verified collection of SWF/module compatibility overrides loaded from `patches/manifest.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PatchManifest {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    #[serde(default)]
    pub patches: Vec<PatchEntry>,
    #[serde(skip)]
    base_dir: PathBuf,
}

impl PatchManifest {
    /// Creates an empty manifest with no overrides.
    pub fn empty() -> Self {
        Self {
            version: default_schema_version(),
            patches: Vec::new(),
            base_dir: PathBuf::new(),
        }
    }

    /// Loads and validates a manifest file (e.g., `patches/manifest.json`).
    pub fn load_from_file(manifest_path: impl AsRef<Path>) -> Result<Self, PatchManifestError> {
        let path = manifest_path.as_ref();
        let raw = fs::read_to_string(path).map_err(|source| PatchManifestError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let base_dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(PathBuf::new);
        Self::from_json_str(&raw, base_dir)
    }

    /// Loads `patches_dir/manifest.json`.
    pub fn load_from_dir(patches_dir: impl AsRef<Path>) -> Result<Self, PatchManifestError> {
        Self::load_from_file(patches_dir.as_ref().join("manifest.json"))
    }

    /// Loads a manifest file, returning [`PatchManifest::empty`] if the file does not exist.
    pub fn load_or_empty(manifest_path: impl AsRef<Path>) -> Result<Self, PatchManifestError> {
        let path = manifest_path.as_ref();
        match Self::load_from_file(path) {
            Ok(manifest) => Ok(manifest),
            Err(PatchManifestError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(Self::empty())
            }
            Err(err) => Err(err),
        }
    }

    /// Parses and validates a manifest from a JSON string with an explicit root directory.
    pub fn from_json_str(
        json: &str,
        base_dir: impl Into<PathBuf>,
    ) -> Result<Self, PatchManifestError> {
        let mut manifest: PatchManifest = serde_json::from_str(json)?;
        manifest.base_dir = base_dir.into();
        manifest.normalize_and_validate()?;
        Ok(manifest)
    }

    /// Returns the base directory used to resolve relative `override_file` paths.
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    /// Returns all manifest entries.
    pub fn entries(&self) -> &[PatchEntry] {
        &self.patches
    }

    /// Verifies `url` and `source_bytes` against enabled manifest entries.
    pub fn verify_url_and_source(&self, url: &str, source_bytes: &[u8]) -> PatchVerifyStatus {
        self.resolve_override_bytes(url, source_bytes).0
    }

    /// Verifies `url` and `source_bytes`, returning `Some(override_bytes)` ONLY when
    /// the status is [`PatchVerifyStatus::Verified`].
    pub fn resolve_override_bytes(
        &self,
        url: &str,
        source_bytes: &[u8],
    ) -> (PatchVerifyStatus, Option<Vec<u8>>) {
        let matching: Vec<&PatchEntry> = self
            .patches
            .iter()
            .filter(|entry| entry.enabled && glob_match(&entry.url_glob, url))
            .collect();

        if matching.is_empty() {
            return (PatchVerifyStatus::NoMatch, None);
        }

        let actual_source_sha256 = sha256_hex(source_bytes);

        // If multiple entries target the same URL glob (e.g. multiple historical builds),
        // prefer the entry whose expected source SHA-256 matches the live SWF bytes.
        let Some(entry) = matching
            .iter()
            .copied()
            .find(|e| e.expected_source_sha256 == actual_source_sha256)
        else {
            let first = matching[0];
            return (
                PatchVerifyStatus::HashMismatchDegraded {
                    entry_id: first.id.clone(),
                    expected_sha256: first.expected_source_sha256.clone(),
                    actual_sha256: actual_source_sha256,
                },
                None,
            );
        };

        let Some(override_path) = resolve_safe_override_path(&self.base_dir, &entry.override_file)
        else {
            return (
                PatchVerifyStatus::Missing {
                    entry_id: entry.id.clone(),
                    override_path: PathBuf::from(&entry.override_file),
                    reason: "override_file must be a safe relative path without '..'".to_owned(),
                },
                None,
            );
        };

        let override_bytes = match fs::read(&override_path) {
            Ok(bytes) => bytes,
            Err(err) => {
                return (
                    PatchVerifyStatus::Missing {
                        entry_id: entry.id.clone(),
                        override_path,
                        reason: err.to_string(),
                    },
                    None,
                );
            }
        };

        let actual_override_sha256 = sha256_hex(&override_bytes);
        if let Some(expected_override) = &entry.expected_override_sha256 {
            if &actual_override_sha256 != expected_override {
                return (
                    PatchVerifyStatus::Missing {
                        entry_id: entry.id.clone(),
                        override_path,
                        reason: format!(
                            "override file SHA-256 mismatch (expected {expected_override}, got {actual_override_sha256})"
                        ),
                    },
                    None,
                );
            }
        }

        (
            PatchVerifyStatus::Verified {
                entry_id: entry.id.clone(),
                override_path,
                source_sha256: actual_source_sha256,
                override_sha256: actual_override_sha256,
            },
            Some(override_bytes),
        )
    }

    fn normalize_and_validate(&mut self) -> Result<(), PatchManifestError> {
        for entry in &mut self.patches {
            entry.id = entry.id.trim().to_owned();
            if entry.id.is_empty() {
                return Err(PatchManifestError::InvalidEntry {
                    id: "<empty>".to_owned(),
                    reason: "entry id must not be empty".to_owned(),
                });
            }
            if entry.url_glob.trim().is_empty() {
                return Err(PatchManifestError::InvalidEntry {
                    id: entry.id.clone(),
                    reason: "url_glob must not be empty".to_owned(),
                });
            }
            entry.expected_source_sha256 = entry.expected_source_sha256.trim().to_ascii_lowercase();
            if !is_valid_sha256_hex(&entry.expected_source_sha256) {
                return Err(PatchManifestError::InvalidEntry {
                    id: entry.id.clone(),
                    reason: "expected_source_sha256 must be 64 hexadecimal characters".to_owned(),
                });
            }
            if entry.override_file.trim().is_empty() {
                return Err(PatchManifestError::InvalidEntry {
                    id: entry.id.clone(),
                    reason: "override_file must not be empty".to_owned(),
                });
            }
            if let Some(ref mut hash) = entry.expected_override_sha256 {
                *hash = hash.trim().to_ascii_lowercase();
                if !is_valid_sha256_hex(hash) {
                    return Err(PatchManifestError::InvalidEntry {
                        id: entry.id.clone(),
                        reason: "expected_override_sha256 must be 64 hexadecimal characters"
                            .to_owned(),
                    });
                }
            }
        }
        Ok(())
    }
}

/// Computes the lowercase 64-character hexadecimal SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for &b in digest.as_slice() {
        out.push(HEX_LUT[(b >> 4) as usize] as char);
        out.push(HEX_LUT[(b & 0x0f) as usize] as char);
    }
    out
}

/// Iterative glob matcher supporting `*` (0+ chars) and `?` (1 char).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx: usize = 0;

    while t < txt.len() {
        if p < pat.len() && (pat[p] == '?' || pat[p] == txt[t]) {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star_idx = Some(p);
            match_idx = t;
            p += 1;
        } else if let Some(star) = star_idx {
            p = star + 1;
            match_idx += 1;
            t = match_idx;
        } else {
            return false;
        }
    }

    while p < pat.len() && pat[p] == '*' {
        p += 1;
    }

    p == pat.len()
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn resolve_safe_override_path(base_dir: &Path, override_file: &str) -> Option<PathBuf> {
    let rel = Path::new(override_file);
    if rel.is_absolute() {
        return None;
    }
    let mut resolved = base_dir.to_path_buf();
    let mut has_normal = false;
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => {
                resolved.push(part);
                has_normal = true;
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if has_normal {
        Some(resolved)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    struct TempPatchDir(PathBuf);

    impl TempPatchDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(1);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "aoqi_compat_patch_{label}_{}_{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp patch dir");
            Self(path)
        }
    }

    impl Drop for TempPatchDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn glob_match_handles_wildcards_and_exact_urls() {
        assert!(glob_match(
            "http://aoqi.100bt.com/play/start~*.swf",
            "http://aoqi.100bt.com/play/start~20260618.swf"
        ));
        assert!(glob_match(
            "*/play/ui/login~????.swf",
            "http://aoqi.100bt.com/play/ui/login~2026.swf"
        ));
        assert!(!glob_match(
            "*/play/ui/login~????.swf",
            "http://aoqi.100bt.com/play/ui/login~202606.swf"
        ));
        assert!(!glob_match(
            "http://aoqi.100bt.com/play/start~*.swf",
            "http://aoqi.100bt.com/play/common~20260618.swf"
        ));
    }

    #[test]
    fn verifies_matching_sha256_and_degrades_safely_on_game_update() {
        let dir = TempPatchDir::new("verify_degrade");
        let original_swf = b"CWS\x0aoriginal-start-swf-v1";
        let patched_swf = b"CWS\x0aclean-room-compat-swf-v1";
        let orig_hash = sha256_hex(original_swf);
        let patch_hash = sha256_hex(patched_swf);

        fs::create_dir_all(dir.0.join("overrides")).unwrap();
        fs::write(dir.0.join("overrides/start.swf"), patched_swf).unwrap();
        fs::write(
            dir.0.join("manifest.json"),
            serde_json::json!({
                "version": 1,
                "patches": [{
                    "id": "start-compat",
                    "description": "Clean-room startup shim",
                    "enabled": true,
                    "url_glob": "http://aoqi.100bt.com/play/start~*.swf",
                    "expected_source_sha256": orig_hash,
                    "override_file": "overrides/start.swf",
                    "expected_override_sha256": patch_hash
                }]
            })
            .to_string(),
        )
        .unwrap();

        let manifest = PatchManifest::load_from_dir(&dir.0).unwrap();
        let url = "http://aoqi.100bt.com/play/start~20260618.swf";

        // Matching URL + source SHA-256 -> Verified & returns override bytes.
        let (status, bytes) = manifest.resolve_override_bytes(url, original_swf);
        assert!(status.is_verified());
        assert_eq!(bytes.as_deref(), Some(patched_swf.as_slice()));

        // Simulated game update changes upstream SWF bytes -> HashMismatchDegraded & None.
        let updated_swf = b"CWS\x0aoriginal-start-swf-v2-game-updated";
        let (status, bytes) = manifest.resolve_override_bytes(url, updated_swf);
        assert!(status.is_degraded());
        assert!(bytes.is_none());
        match status {
            PatchVerifyStatus::HashMismatchDegraded {
                entry_id,
                expected_sha256,
                actual_sha256,
            } => {
                assert_eq!(entry_id, "start-compat");
                assert_eq!(expected_sha256, orig_hash);
                assert_eq!(actual_sha256, sha256_hex(updated_swf));
            }
            other => panic!("unexpected status: {other:?}"),
        }

        // Non-matching URL -> NoMatch.
        let (status, bytes) = manifest
            .resolve_override_bytes("http://aoqi.100bt.com/play/common~1.swf", original_swf);
        assert_eq!(status, PatchVerifyStatus::NoMatch);
        assert!(bytes.is_none());
    }

    #[test]
    fn reports_missing_for_absent_corrupt_or_traversal_override_files() {
        let dir = TempPatchDir::new("missing");
        let original_swf = b"CWS\x0aoriginal-module";
        let orig_hash = sha256_hex(original_swf);

        // 1. Missing override file on disk.
        let manifest = PatchManifest::from_json_str(
            &serde_json::json!({
                "version": 1,
                "patches": [{
                    "id": "missing-file",
                    "url_glob": "*mod*.swf",
                    "expected_source_sha256": orig_hash,
                    "override_file": "overrides/does_not_exist.swf"
                }]
            })
            .to_string(),
            &dir.0,
        )
        .unwrap();
        let (status, bytes) = manifest.resolve_override_bytes("http://aoqi.100bt.com/mod.swf", original_swf);
        assert!(status.is_missing());
        assert!(bytes.is_none());

        // 2. Path traversal override_file rejected safely.
        let traversal = PatchManifest::from_json_str(
            &serde_json::json!({
                "version": 1,
                "patches": [{
                    "id": "escape-attempt",
                    "url_glob": "*mod*.swf",
                    "expected_source_sha256": orig_hash,
                    "override_file": "../secret.swf"
                }]
            })
            .to_string(),
            &dir.0,
        )
        .unwrap();
        let (status, bytes) =
            traversal.resolve_override_bytes("http://aoqi.100bt.com/mod.swf", original_swf);
        assert!(status.is_missing());
        assert!(bytes.is_none());

        // 3. Corrupted override file fails expected_override_sha256 check.
        fs::write(dir.0.join("bad.swf"), b"tampered").unwrap();
        let bad_hash = PatchManifest::from_json_str(
            &serde_json::json!({
                "version": 1,
                "patches": [{
                    "id": "corrupt-override",
                    "url_glob": "*mod*.swf",
                    "expected_source_sha256": orig_hash,
                    "override_file": "bad.swf",
                    "expected_override_sha256": sha256_hex(b"expected")
                }]
            })
            .to_string(),
            &dir.0,
        )
        .unwrap();
        let (status, bytes) =
            bad_hash.resolve_override_bytes("http://aoqi.100bt.com/mod.swf", original_swf);
        assert!(status.is_missing());
        assert!(bytes.is_none());

        // 4. load_or_empty returns empty manifest when manifest.json does not exist.
        let empty = PatchManifest::load_or_empty(dir.0.join("nonexistent.json")).unwrap();
        assert!(empty.entries().is_empty());
    }

    #[test]
    fn selects_matching_revision_among_multiple_entries_and_ignores_disabled() {
        let dir = TempPatchDir::new("multi_rev");
        let swf_v1 = b"CWS\x0astart-v1";
        let swf_v2 = b"CWS\x0astart-v2";
        let override_v2 = b"CWS\x0aoverride-for-v2";
        fs::write(dir.0.join("v2.swf"), override_v2).unwrap();

        let manifest = PatchManifest::from_json_str(
            &serde_json::json!({
                "version": 1,
                "patches": [
                    {
                        "id": "disabled-v1",
                        "enabled": false,
                        "url_glob": "*/start~*.swf",
                        "expected_source_sha256": sha256_hex(swf_v1),
                        "override_file": "v1.swf"
                    },
                    {
                        "id": "enabled-v1",
                        "enabled": true,
                        "url_glob": "*/start~*.swf",
                        "expected_source_sha256": sha256_hex(swf_v1).to_ascii_uppercase(),
                        "override_file": "missing_v1.swf"
                    },
                    {
                        "id": "enabled-v2",
                        "enabled": true,
                        "url_glob": "*/start~*.swf",
                        "expected_source_sha256": sha256_hex(swf_v2).to_ascii_uppercase(),
                        "override_file": "v2.swf"
                    }
                ]
            })
            .to_string(),
            &dir.0,
        )
        .unwrap();

        // v2 bytes select enabled-v2 even though enabled-v1 came first.
        let (status, bytes) = manifest
            .resolve_override_bytes("http://aoqi.100bt.com/play/start~20260701.swf", swf_v2);
        assert!(matches!(
            status,
            PatchVerifyStatus::Verified { ref entry_id, .. } if entry_id == "enabled-v2"
        ));
        assert_eq!(bytes.as_deref(), Some(override_v2.as_slice()));

        // Unknown v3 bytes degrade cleanly.
        let status = manifest
            .verify_url_and_source("http://aoqi.100bt.com/play/start~20260801.swf", b"v3-new");
        assert!(status.is_degraded());
    }

    #[test]
    fn rejects_malformed_manifest_entries_on_load() {
        let valid_hash = sha256_hex(b"ok");
        let invalid_cases = [
            serde_json::json!({
                "patches": [{
                    "id": "",
                    "url_glob": "*.swf",
                    "expected_source_sha256": valid_hash,
                    "override_file": "a.swf"
                }]
            }),
            serde_json::json!({
                "patches": [{
                    "id": "bad-hash",
                    "url_glob": "*.swf",
                    "expected_source_sha256": "not-64-hex",
                    "override_file": "a.swf"
                }]
            }),
            serde_json::json!({
                "patches": [{
                    "id": "bad-override-hash",
                    "url_glob": "*.swf",
                    "expected_source_sha256": valid_hash,
                    "override_file": "a.swf",
                    "expected_override_sha256": "zzzz"
                }]
            }),
            serde_json::json!({
                "patches": [{
                    "id": "empty-glob",
                    "url_glob": "   ",
                    "expected_source_sha256": valid_hash,
                    "override_file": "a.swf"
                }]
            }),
        ];

        for case in invalid_cases {
            let err = PatchManifest::from_json_str(&case.to_string(), PathBuf::new()).unwrap_err();
            assert!(matches!(err, PatchManifestError::InvalidEntry { .. }));
        }

        let err = PatchManifest::from_json_str("{broken json", PathBuf::new()).unwrap_err();
        assert!(matches!(err, PatchManifestError::Json(_)));
    }
}
