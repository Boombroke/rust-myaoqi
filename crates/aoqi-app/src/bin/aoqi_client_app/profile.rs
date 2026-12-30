//! A client owns a single profile for its lifetime or until a successful switch.
//! Keep the installation root and profiles_dir stable. Never fall back to a
//! shared queue, cache or replay store when a profile cannot be opened.
use std::fs::{self, File};
use std::sync::mpsc::Receiver;

use anyhow::{ensure, Context, Result};
use aoqi_automation::AutomationHub;
use aoqi_compat::PacketTap;
use aoqi_config::{sanitize_account_id, AppSettings, RuntimePaths};
use aoqi_protocol::XtPacket;
use aoqi_telemetry::Logger;

pub struct ProfileLease {
    _owner: File,
    // A named child must never overwrite the launching client's settings.
    pub independent: bool,
}

impl ProfileLease {
    pub fn open(
        paths: &RuntimePaths,
        settings: &mut AppSettings,
        independent: bool,
    ) -> Result<(Self, RuntimePaths)> {
        let id = &settings.active_account_id;
        ensure!(sanitize_account_id(id) == *id, "无效账号目录");
        let dir = paths.account_profile_dir(id);
        fs::create_dir_all(&dir)?;
        let owner = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("client.lock"))?;
        owner
            .try_lock()
            .context("该账号已有客户端在运行，或无法锁定账号目录")?;
        let mut scoped = paths.clone();
        scoped.data_dir = dir.clone();
        scoped.replays_dir = dir.join("replays");
        scoped.cache_dir = dir.join("cache");
        scoped.settings_file = dir.join("settings.toml");
        scoped.ensure_base_dirs()?;
        let base = RuntimePaths::from_root(paths.root.clone());
        let (legacy, _) = AppSettings::load_or_create(&base)?;
        if scoped.settings_file.try_exists()? {
            let (stored, _) = AppSettings::load_or_create(&scoped)?;
            ensure!(
                stored.active_account_id == *id,
                "账号配置归属不匹配，已阻止加载"
            );
            settings.game = stored.game;
            settings.queue = stored.queue;
            settings.daily_preset = stored.daily_preset;
            settings.strategy = stored.strategy;
            if independent {
                settings.display = stored.display;
                settings.performance = stored.performance;
            }
        } else if legacy.active_account_id != *id {
            settings.game = Default::default();
            settings.queue = Default::default();
            settings.daily_preset = Default::default();
            settings.strategy = Default::default();
            settings.performance.headless_grind_0fps = false;
        } else {
            settings.game = legacy.game;
            settings.queue = legacy.queue;
            settings.daily_preset = legacy.daily_preset;
            settings.strategy = legacy.strategy;
        }
        Ok((
            Self {
                _owner: owner,
                independent,
            },
            scoped,
        ))
    }

    pub fn save(&self, paths: &RuntimePaths, settings: &AppSettings) -> std::io::Result<()> {
        if paths.data_dir != paths.account_profile_dir(&settings.active_account_id) {
            return Err(std::io::Error::other("账号已变化，拒绝跨账号写入配置"));
        }
        settings.save(&paths.settings_file)?;
        if !self.independent {
            settings.save(&paths.root.join("settings.toml"))?;
        }
        Ok(())
    }
}

pub fn bind_session(
    paths: &RuntimePaths,
    settings: &AppSettings,
    logger: Logger,
) -> (AutomationHub, PacketTap, Receiver<XtPacket>) {
    let hub = AutomationHub::from_runtime_paths(paths, logger);
    hub.apply_settings(settings);
    let observer = hub.clone();
    let tap = PacketTap::with_callback(move |pkt| {
        observer.observe_packet(pkt);
    });
    let rx = tap.subscribe_channel();
    (hub, tap, rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aoqi_protocol::AccountProfileSummary;

    #[test]
    fn profiles_do_not_inherit_jobs_checkpoints_replays_or_late_packets() {
        let root = std::env::temp_dir().join(format!(
            "aoqi-isolation-{}-{}",
            std::process::id(),
            aoqi_telemetry::unix_millis()
        ));
        let paths = RuntimePaths::from_root(root.clone());
        let mut a = AppSettings::default();
        a.accounts.push(AccountProfileSummary {
            id: "alt".into(),
            ..a.accounts[0].clone()
        });
        a.daily_preset.auto_run_on_login = true;
        a.save(&paths.settings_file).unwrap();
        let (lease, first) = ProfileLease::open(&paths, &mut a, false).unwrap();
        lease.save(&first, &a).unwrap();
        assert!(ProfileLease::open(&paths, &mut a, true).is_err());
        let (old, late, _) = bind_session(&first, &a, Logger::in_memory());
        fs::write(first.data_dir.join("queue_checkpoint.json"), "old").unwrap();
        fs::write(first.replays_dir.join("test.json"), "{}").unwrap();
        let mut b = a.clone();
        b.active_account_id = "alt".into();
        let (second_lease, second) = ProfileLease::open(&first, &mut b, true).unwrap();
        let (new, _, inbound) = bind_session(&second, &b, Logger::in_memory());
        late.feed_inbound(b"%xt%TaskExtension%6_0%1%{\"tl\":[{\"id\":1,\"t\":101,\"s\":1}]}\0");
        assert_eq!(old.world_snapshot().tasks.len(), 1);
        assert!(new.world_snapshot().tasks.is_empty() && inbound.try_recv().is_err());
        assert!(!new.recover_queue_checkpoint(None).unwrap());
        assert_ne!(first.replays_dir, second.replays_dir);
        assert!(!b.daily_preset.auto_run_on_login);
        assert!(lease.save(&first, &b).is_err());
        second_lease.save(&second, &b).unwrap();
        assert_eq!(
            AppSettings::load_or_create(&paths)
                .unwrap()
                .0
                .active_account_id,
            "default"
        );
        drop((lease, second_lease));
        fs::remove_dir_all(root).unwrap();
    }
}
