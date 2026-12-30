//! Multi-account supervisor registry ensuring strict per-account isolation.
//!
//! [`InstanceManager`] tracks `account_id -> Supervisor` slots and enforces
//! that no two live supervisors share either the same sanitized `account_id` or
//! the same underlying profile directory (preventing session cookie, Flash
//! SharedObject, and asset-cache corruption).

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use aoqi_config::{sanitize_account_id, AppSettings, RuntimePaths};
use aoqi_protocol::TelemetrySnapshot;
use aoqi_telemetry::{Logger, TelemetryHistory};

use crate::supervisor::{LaunchSpec, Supervisor, SupervisorCommand};

/// Error returned by [`InstanceManager`] lifecycle operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstanceError {
    /// A supervisor slot is already active for this sanitized account ID.
    AccountAlreadyRunning {
        account_id: String,
        profile_dir: PathBuf,
    },
    /// Another active account slot already owns the same profile directory.
    ProfileDirConflict {
        account_id: String,
        conflicting_account_id: String,
        profile_dir: PathBuf,
    },
    /// No active supervisor slot exists for the requested account ID.
    AccountNotFound { account_id: String },
}

impl fmt::Display for InstanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AccountAlreadyRunning {
                account_id,
                profile_dir,
            } => write!(
                f,
                "账号 \"{account_id}\" 已存在运行中的实例（数据目录：{}），禁止重复启动以防存档与缓存损坏",
                profile_dir.display()
            ),
            Self::ProfileDirConflict {
                account_id,
                conflicting_account_id,
                profile_dir,
            } => write!(
                f,
                "账号 \"{account_id}\" 的配置目录 {} 与已运行账号 \"{conflicting_account_id}\" 冲突，已拒绝启动",
                profile_dir.display()
            ),
            Self::AccountNotFound { account_id } => {
                write!(f, "未找到账号 \"{account_id}\" 对应的活动实例")
            }
        }
    }
}

impl std::error::Error for InstanceError {}

struct AccountSlot {
    supervisor: Supervisor,
    profile_dir: PathBuf,
    profile_key: String,
}

/// Manages multiple isolated account supervisors (`account_id -> Supervisor`).
///
/// Dropping `InstanceManager` calls [`Self::stop_all`], guaranteeing zero
/// orphaned processes across every managed account.
#[derive(Default)]
pub struct InstanceManager {
    slots: BTreeMap<String, AccountSlot>,
}

impl fmt::Debug for InstanceManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<&String> = self.slots.keys().collect();
        f.debug_struct("InstanceManager")
            .field("active_accounts", &keys)
            .finish()
    }
}

impl InstanceManager {
    pub fn new() -> Self {
        Self {
            slots: BTreeMap::new(),
        }
    }

    /// Launches a supervised engine slot for `account_id` using a [`LaunchSpec`]
    /// derived from `settings` and `paths`.
    #[allow(clippy::too_many_arguments)]
    pub fn launch_account(
        &mut self,
        account_id: &str,
        settings: AppSettings,
        paths: RuntimePaths,
        ipc_port: Option<u16>,
        ipc_token: Option<String>,
        logger: Logger,
        history: Option<TelemetryHistory>,
        autostart: bool,
    ) -> Result<(), InstanceError> {
        let sanitized = sanitize_account_id(account_id);
        let spec = LaunchSpec::from_settings(&settings, &paths, &sanitized, ipc_port, ipc_token);
        self.launch_with_spec(spec, settings, paths, logger, history, autostart)
    }

    /// Launches a supervised engine slot from an explicit [`LaunchSpec`],
    /// rejecting duplicate account IDs and overlapping profile directories.
    pub fn launch_with_spec(
        &mut self,
        mut spec: LaunchSpec,
        settings: AppSettings,
        paths: RuntimePaths,
        logger: Logger,
        history: Option<TelemetryHistory>,
        autostart: bool,
    ) -> Result<(), InstanceError> {
        let account_id = sanitize_account_id(&spec.account_id);
        spec.account_id = account_id.clone();

        if let Some(existing) = self.slots.get(&account_id) {
            return Err(InstanceError::AccountAlreadyRunning {
                account_id,
                profile_dir: existing.profile_dir.clone(),
            });
        }

        let profile_dir = spec.profile_dir.clone();
        let profile_key = normalize_profile_key(&profile_dir);

        if let Some((conflict_id, _)) = self
            .slots
            .iter()
            .find(|(_, slot)| slot.profile_key == profile_key)
        {
            return Err(InstanceError::ProfileDirConflict {
                account_id,
                conflicting_account_id: conflict_id.clone(),
                profile_dir,
            });
        }

        let supervisor = Supervisor::spawn(spec, settings, paths, logger, history, autostart);
        self.slots.insert(
            account_id,
            AccountSlot {
                supervisor,
                profile_dir,
                profile_key,
            },
        );
        Ok(())
    }

    /// Stops and removes the supervisor slot for `account_id`.
    pub fn stop_account(&mut self, account_id: &str) -> Result<(), InstanceError> {
        let account_id = sanitize_account_id(account_id);
        let mut slot = self
            .slots
            .remove(&account_id)
            .ok_or(InstanceError::AccountNotFound { account_id })?;
        slot.supervisor.shutdown();
        Ok(())
    }

    /// Synchronously stops and removes every active supervisor slot.
    pub fn stop_all(&mut self) {
        let slots = std::mem::take(&mut self.slots);
        for (_, mut slot) in slots {
            slot.supervisor.shutdown();
        }
    }

    /// Returns `(account_id, TelemetrySnapshot)` for every managed account slot
    /// in deterministic sorted order.
    pub fn active_accounts(&self) -> Vec<(String, TelemetrySnapshot)> {
        self.slots
            .iter()
            .map(|(id, slot)| (id.clone(), slot.supervisor.snapshot()))
            .collect()
    }

    /// Sends a [`SupervisorCommand`] to an active account slot.
    pub fn send_command(
        &self,
        account_id: &str,
        command: SupervisorCommand,
    ) -> Result<(), InstanceError> {
        let account_id = sanitize_account_id(account_id);
        let slot = self
            .slots
            .get(&account_id)
            .ok_or(InstanceError::AccountNotFound { account_id })?;
        slot.supervisor.send(command);
        Ok(())
    }

    /// Returns the latest [`TelemetrySnapshot`] for `account_id`, if active.
    pub fn snapshot(&self, account_id: &str) -> Option<TelemetrySnapshot> {
        let account_id = sanitize_account_id(account_id);
        self.slots.get(&account_id).map(|s| s.supervisor.snapshot())
    }

    /// Returns a reference to the [`Supervisor`] for `account_id`, if active.
    pub fn get(&self, account_id: &str) -> Option<&Supervisor> {
        let account_id = sanitize_account_id(account_id);
        self.slots.get(&account_id).map(|s| &s.supervisor)
    }

    /// Returns a mutable reference to the [`Supervisor`] for `account_id`, if active.
    pub fn get_mut(&mut self, account_id: &str) -> Option<&mut Supervisor> {
        let account_id = sanitize_account_id(account_id);
        self.slots.get_mut(&account_id).map(|s| &mut s.supervisor)
    }

    /// Returns `true` if a live supervisor slot exists for `account_id`.
    pub fn is_account_active(&self, account_id: &str) -> bool {
        let account_id = sanitize_account_id(account_id);
        self.slots.contains_key(&account_id)
    }

    /// Returns the number of currently managed account slots.
    pub fn active_count(&self) -> usize {
        self.slots.len()
    }

    /// Returns the isolated profile directory owned by `account_id`, if active.
    pub fn profile_dir_for(&self, account_id: &str) -> Option<&Path> {
        let account_id = sanitize_account_id(account_id);
        self.slots.get(&account_id).map(|s| s.profile_dir.as_path())
    }
}

impl Drop for InstanceManager {
    fn drop(&mut self) {
        self.stop_all();
    }
}

/// Produces a normalized comparison key for profile directory collision checks,
/// handling `.` / `..` segments, mixed separators, and Windows case-insensitivity.
fn normalize_profile_key(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| lexical_normalize(path));
    let mut s = resolved.to_string_lossy().into_owned();
    if cfg!(windows) {
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            s = stripped.to_owned();
        }
        s = s.replace('\\', "/");
        while s.len() > 3 && s.ends_with('/') {
            s.pop();
        }
        s.to_ascii_lowercase()
    } else {
        while s.len() > 1 && s.ends_with('/') {
            s.pop();
        }
        s
    }
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use aoqi_protocol::{EngineBackendKind, EngineState};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_root(tag: &str) -> PathBuf {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "aoqi_multi_test_{tag}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn quiet_settings() -> AppSettings {
        let mut s = AppSettings::default();
        s.memory_csv = false;
        s
    }

    #[test]
    fn instance_manager_rejects_duplicate_account_and_sanitized_aliases() {
        let root = temp_root("dup_acc");
        let paths = RuntimePaths::from_root(&root);
        let mut mgr = InstanceManager::new();

        mgr.launch_account(
            "main_1",
            quiet_settings(),
            paths.clone(),
            Some(19_001),
            Some("tok1".to_owned()),
            Logger::in_memory(),
            None,
            false,
        )
        .expect("first launch succeeds");

        // Exact duplicate fails.
        let dup = mgr.launch_account(
            "main_1",
            quiet_settings(),
            paths.clone(),
            Some(19_002),
            Some("tok2".to_owned()),
            Logger::in_memory(),
            None,
            false,
        );
        assert!(matches!(
            dup,
            Err(InstanceError::AccountAlreadyRunning { ref account_id, .. })
                if account_id == "main_1"
        ));

        // Alias that sanitizes to the same account_id ("main 1" -> "main_1") also fails.
        let alias = mgr.launch_account(
            "  main 1  ",
            quiet_settings(),
            paths.clone(),
            Some(19_003),
            Some("tok3".to_owned()),
            Logger::in_memory(),
            None,
            false,
        );
        assert!(matches!(
            alias,
            Err(InstanceError::AccountAlreadyRunning { ref account_id, .. })
                if account_id == "main_1"
        ));

        assert_eq!(mgr.active_count(), 1);
        mgr.stop_all();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn instance_manager_rejects_conflicting_profile_dir_across_different_accounts() {
        let root = temp_root("profile_conflict");
        let paths = RuntimePaths::from_root(&root);
        let shared_profile = root.join("data").join("profiles").join("shared_slot");
        let mut mgr = InstanceManager::new();

        let spec_a = LaunchSpec::custom(
            EngineBackendKind::Mock,
            "acc_a",
            root.join("mock.exe"),
            vec![],
            root.clone(),
            shared_profile.clone(),
        );
        mgr.launch_with_spec(
            spec_a,
            quiet_settings(),
            paths.clone(),
            Logger::in_memory(),
            None,
            false,
        )
        .expect("acc_a succeeds");

        // Different account_id pointing to the same profile directory (with mixed
        // separators and `./` segment) must be rejected.
        let aliased_profile = root
            .join("data")
            .join("profiles")
            .join(".")
            .join("SHARED_SLOT");
        let conflicting_dir = if cfg!(windows) {
            aliased_profile
        } else {
            root.join("data").join("profiles").join(".").join("shared_slot")
        };

        let spec_b = LaunchSpec::custom(
            EngineBackendKind::Mock,
            "acc_b",
            root.join("mock.exe"),
            vec![],
            root.clone(),
            conflicting_dir,
        );
        let res = mgr.launch_with_spec(
            spec_b,
            quiet_settings(),
            paths,
            Logger::in_memory(),
            None,
            false,
        );
        assert!(matches!(
            res,
            Err(InstanceError::ProfileDirConflict {
                ref account_id,
                ref conflicting_account_id,
                ..
            }) if account_id == "acc_b" && conflicting_account_id == "acc_a"
        ));

        assert_eq!(mgr.active_count(), 1);
        mgr.stop_all();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn instance_manager_supports_multiple_isolated_accounts_stop_and_relaunch() {
        let root = temp_root("multi_stop_relaunch");
        let paths = RuntimePaths::from_root(&root);
        let mut mgr = InstanceManager::new();

        for (id, port) in [("alt_b", 19_102), ("alt_a", 19_101), ("default", 19_100)] {
            mgr.launch_account(
                id,
                quiet_settings(),
                paths.clone(),
                Some(port),
                Some(format!("tok_{id}")),
                Logger::in_memory(),
                None,
                false,
            )
            .expect("launch isolated account");
        }

        assert_eq!(mgr.active_count(), 3);
        assert!(mgr.is_account_active("alt_a"));
        assert_ne!(
            mgr.profile_dir_for("alt_a"),
            mgr.profile_dir_for("alt_b")
        );

        let active = mgr.active_accounts();
        let ids: Vec<&str> = active.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["alt_a", "alt_b", "default"]);
        for (_, snap) in &active {
            assert_eq!(snap.state, EngineState::Stopped);
        }

        // Stop one account and verify it can be cleanly re-launched.
        mgr.stop_account("alt_a").expect("stop alt_a");
        assert!(!mgr.is_account_active("alt_a"));
        assert_eq!(mgr.active_count(), 2);
        assert!(matches!(
            mgr.stop_account("alt_a"),
            Err(InstanceError::AccountNotFound { .. })
        ));

        mgr.launch_account(
            "alt_a",
            quiet_settings(),
            paths.clone(),
            Some(19_105),
            Some("tok_relaunch".to_owned()),
            Logger::in_memory(),
            None,
            false,
        )
        .expect("relaunch alt_a succeeds after stop");
        assert_eq!(mgr.active_count(), 3);

        mgr.stop_all();
        assert_eq!(mgr.active_count(), 0);
        assert!(mgr.active_accounts().is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn instance_manager_drop_terminates_all_live_instances_without_orphans() {
        use std::thread;
        use std::time::{Duration, Instant};

        let root = temp_root("multi_drop");
        let paths = RuntimePaths::from_root(&root);
        let cmd_exe = std::env::var_os("ComSpec")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe"));

        let mut mgr = InstanceManager::new();
        for acc in ["slot_1", "slot_2"] {
            let spec = LaunchSpec::custom(
                EngineBackendKind::Mock,
                acc,
                cmd_exe.clone(),
                vec!["/C".to_owned(), "ping -n 30 127.0.0.1 >nul".to_owned()],
                root.clone(),
                paths.account_profile_dir(acc),
            );
            mgr.launch_with_spec(
                spec,
                quiet_settings(),
                paths.clone(),
                Logger::in_memory(),
                None,
                true,
            )
            .expect("launch live slot");
        }

        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            let active = mgr.active_accounts();
            if active.len() == 2
                && active
                    .iter()
                    .all(|(_, s)| s.state == EngineState::Running && s.pid.is_some())
            {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        let pids: Vec<u32> = mgr
            .active_accounts()
            .into_iter()
            .map(|(_, s)| s.pid.expect("slot must be running"))
            .collect();
        assert_eq!(pids.len(), 2);
        assert_ne!(pids[0], pids[1]);

        let handles: Vec<isize> = pids
            .iter()
            .map(|&pid| aoqi_win32::open_process_by_pid(pid).expect("open slot pid"))
            .collect();

        // Drop InstanceManager and verify both live child processes exit promptly.
        drop(mgr);

        for (idx, h) in handles.into_iter().enumerate() {
            let wait_start = Instant::now();
            let mut exited = false;
            while wait_start.elapsed() < Duration::from_secs(3) {
                if aoqi_win32::handle_try_wait(h).ok().flatten().is_some() {
                    exited = true;
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            aoqi_win32::close_raw_handle(h);
            assert!(
                exited,
                "slot {} pid {} leaked after InstanceManager::drop",
                idx, pids[idx]
            );
        }

        let _ = fs::remove_dir_all(&root);
    }
}
