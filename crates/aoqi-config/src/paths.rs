//! Runtime filesystem layout and per-account storage isolation.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Sanitize an arbitrary account identifier into a single safe directory name.
///
/// Only ASCII alphanumeric characters, `-`, and `_` are retained; all other
/// characters are mapped to `_`. Empty or purely-punctuation identifiers fall
/// back to `"default"`.
pub fn sanitize_account_id(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "default".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Discovered runtime directories and well-known files for the Aoqi launcher
/// and engine suite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimePaths {
    pub root: PathBuf,
    pub settings_file: PathBuf,
    pub legacy_ini_file: PathBuf,
    pub logs_dir: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub replays_dir: PathBuf,
    pub profiles_dir: PathBuf,
}

impl RuntimePaths {
    /// Discover the runtime root directory.
    ///
    /// Resolution order:
    /// 1. `explicit_root` if supplied (resolved against the current working
    ///    directory when relative).
    /// 2. Executable directory if it already contains `settings.toml` or
    ///    `config.ini`.
    /// 3. Current working directory if it already contains `settings.toml` or
    ///    `config.ini`.
    /// 4. Fallback to the executable directory.
    pub fn discover(explicit_root: Option<PathBuf>) -> io::Result<Self> {
        let cwd = std::env::current_dir()?;
        let exe = std::env::current_exe()?;
        let exe_dir = exe.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();

        let root = if let Some(root) = explicit_root {
            if root.is_absolute() {
                root
            } else {
                cwd.join(root)
            }
        } else if exe_dir.join("settings.toml").exists() || exe_dir.join("config.ini").exists() {
            exe_dir
        } else if cwd.join("settings.toml").exists() || cwd.join("config.ini").exists() {
            cwd
        } else {
            exe_dir
        };

        Ok(Self::from_root(root))
    }

    /// Build a [`RuntimePaths`] rooted at `root`.
    pub fn from_root(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let data_dir = root.join("data");
        Self {
            settings_file: root.join("settings.toml"),
            legacy_ini_file: root.join("config.ini"),
            logs_dir: root.join("logs"),
            cache_dir: data_dir.join("cache"),
            replays_dir: data_dir.join("replays"),
            profiles_dir: data_dir.join("profiles"),
            data_dir,
            root,
        }
    }

    /// Isolated per-account root directory under `data/profiles/<account_id>`.
    pub fn account_profile_dir(&self, account_id: &str) -> PathBuf {
        self.profiles_dir.join(sanitize_account_id(account_id))
    }

    /// Isolated Flash SharedObject / save directory for `account_id`.
    pub fn account_save_dir(&self, account_id: &str) -> PathBuf {
        self.account_profile_dir(account_id).join("save")
    }

    /// Isolated asset cache directory for `account_id`.
    pub fn account_cache_dir(&self, account_id: &str) -> PathBuf {
        self.account_profile_dir(account_id).join("cache")
    }

    /// Dedicated Chromium/Edge user-data profile directory for the H5 fallback backend.
    pub fn h5_profile_dir(&self) -> PathBuf {
        self.data_dir.join("h5").join("profile")
    }

    /// Path to the `aoqi-client` Flash engine executable.
    pub fn client_exe_path(&self) -> PathBuf {
        self.find_binary("aoqi-client")
    }

    /// Path to the `aoqi-mock-engine` deterministic test executable.
    pub fn mock_engine_path(&self) -> PathBuf {
        self.find_binary("aoqi-mock-engine")
    }

    /// Resolve a path that may be relative (anchored at `self.root`) or absolute.
    pub fn resolve_path(&self, rel_or_abs: impl AsRef<Path>) -> PathBuf {
        let p = rel_or_abs.as_ref();
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.root.join(p)
        }
    }

    /// Ensure the standard base directories exist on disk.
    pub fn ensure_base_dirs(&self) -> io::Result<()> {
        for dir in [
            &self.logs_dir,
            &self.data_dir,
            &self.cache_dir,
            &self.replays_dir,
            &self.profiles_dir,
        ] {
            fs::create_dir_all(dir)?;
        }
        Ok(())
    }

    fn find_binary(&self, stem: &str) -> PathBuf {
        let filename = if cfg!(windows) {
            format!("{stem}.exe")
        } else {
            stem.to_owned()
        };

        let in_root = self.root.join(&filename);
        if in_root.exists() {
            return in_root;
        }

        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let sibling = dir.join(&filename);
                if sibling.exists() {
                    return sibling;
                }
            }
        }

        let in_engine = self.root.join("engine").join(&filename);
        if in_engine.exists() {
            return in_engine;
        }

        in_root
    }
}
