//! Configuration, runtime path discovery, hardware auto-tuning, legacy
//! `config.ini` migration, and MyPura 2.0.1 `settings.json` import for the
//! pure-Rust Aoqi Legend suite.

pub mod hardware;
pub mod legacy_ini;
pub mod mypura_import;
pub mod paths;
pub mod settings;

pub use hardware::{classify_gpu, detect_primary_display, HardwareProfile};
pub use paths::{sanitize_account_id, RuntimePaths};
pub use settings::{
    detect_default_browser_path, split_args, AppSettings, DisplaySettings, EngineSettings,
    GameSettings, MemorySettings, PerformanceSettings, DEFAULT_BASE_URL, DEFAULT_CHROME_PATH,
    DEFAULT_EDGE_PATH, DEFAULT_H5_URL, DEFAULT_REFERER, DEFAULT_SWF_URL,
};

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use aoqi_protocol::{
        AccountProfileSummary, BattleMode, DailyItemId, EngineBackendKind, GraphicsBackendPref,
        GrindAction, PanelTab, PerformancePreset, StageQualityPref, ThemeKind,
    };

    use super::*;

    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_test_dir(label: &str) -> PathBuf {
        let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "aoqi_config_test_{}_{}_{}",
            std::process::id(),
            n,
            label
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn toml_round_trip_preserves_all_sections() {
        let mut s = AppSettings::default();
        s.engine.backend = EngineBackendKind::H5Fallback;
        s.engine.width = 1280;
        s.engine.height = 760;
        s.engine.h5_debug_port = 9444;
        s.engine.extra_args = "--no-sandbox --lang=zh-CN".to_owned();
        s.performance.preset = PerformancePreset::HighQuality;
        s.performance.graphics_backend = GraphicsBackendPref::Vulkan;
        s.performance.quality = StageQualityPref::Best;
        s.performance.target_fps = 60;
        s.performance.speed = 5;
        s.game.battle_mode = BattleMode::UltraFast;
        s.game.auto_recovery = true;
        s.game.auto_elite = true;
        s.game.window_scale = 125;
        s.game.ranking = 3;
        s.game.poster_path = r"D:\assets\poster.png".to_owned();
        s.display.theme = ThemeKind::MidnightNeon;
        s.display.muted = true;
        s.display.volume = 0.42;
        s.display.panel_tab = PanelTab::Queue;
        s.display.pet_enabled = true;
        s.display.pet_scale_percent = 120;
        s.memory.soft_limit_mb = 1536;
        s.memory.hard_limit_mb = 2560;
        s.daily_preset.items = vec![DailyItemId::Sign, DailyItemId::Rewards, DailyItemId::Hunt];
        s.daily_preset.ratio = [40, 30, 20, 10];
        s.queue.headless = true;
        s.queue.speak = true;
        s.strategy.last_type = Some("boss".to_owned());
        s.strategy.last_name = "神宠挑战".to_owned();
        s.strategy.exclusions = vec!["banned_pet".to_owned()];
        s.accounts.push(AccountProfileSummary {
            id: "alt_01".to_owned(),
            display_name: "小号1".to_owned(),
            notes: "日常挂机".to_owned(),
            has_saved_session: true,
            last_used_ms: 1_700_000_000_000,
            preferred_preset: PerformancePreset::Potato,
        });
        s.active_account_id = "alt_01".to_owned();
        s.cache_max_mb = 1024;

        let toml_text = toml::to_string_pretty(&s).expect("serialize toml");
        let parsed: AppSettings = toml::from_str(&toml_text).expect("deserialize toml");

        assert_eq!(parsed.engine, s.engine);
        assert_eq!(parsed.performance, s.performance);
        assert_eq!(parsed.game, s.game);
        assert_eq!(parsed.display.theme, s.display.theme);
        assert!((parsed.display.volume - 0.42).abs() < 1e-5);
        assert_eq!(parsed.display.panel_tab, PanelTab::Queue);
        assert_eq!(parsed.memory, s.memory);
        assert_eq!(parsed.daily_preset, s.daily_preset);
        assert_eq!(parsed.queue, s.queue);
        assert_eq!(parsed.strategy, s.strategy);
        assert_eq!(parsed.accounts.len(), 2);
        assert_eq!(parsed.accounts[1].id, "alt_01");
        assert_eq!(parsed.active_account_id, "alt_01");
        assert_eq!(parsed.cache_max_mb, 1024);
    }

    #[test]
    fn hardware_profile_preset_rules_boundaries() {
        // RAM <= 8192 -> Potato regardless of cores
        assert_eq!(
            HardwareProfile::from_specs(4096, 2).recommended_preset,
            PerformancePreset::Potato
        );
        assert_eq!(
            HardwareProfile::from_specs(8192, 16).recommended_preset,
            PerformancePreset::Potato
        );

        // Cores <= 4 -> Potato regardless of RAM
        assert_eq!(
            HardwareProfile::from_specs(32_768, 4).recommended_preset,
            PerformancePreset::Potato
        );

        // 8192 < RAM <= 16384 and cores > 4 -> Balanced
        assert_eq!(
            HardwareProfile::from_specs(8193, 6).recommended_preset,
            PerformancePreset::Balanced
        );
        assert_eq!(
            HardwareProfile::from_specs(16_384, 8).recommended_preset,
            PerformancePreset::Balanced
        );

        // RAM > 16384 and cores > 4 -> HighQuality
        assert_eq!(
            HardwareProfile::from_specs(16_385, 6).recommended_preset,
            PerformancePreset::HighQuality
        );
        assert_eq!(
            HardwareProfile::from_specs(32_768, 16).recommended_preset,
            PerformancePreset::HighQuality
        );
    }

    #[test]
    fn hardware_detect_and_summary_zh_are_valid() {
        let hw = HardwareProfile::detect();
        assert!(hw.total_ram_mb >= 256);
        assert!(hw.logical_cores >= 1);
        let summary = hw.summary_zh();
        assert!(summary.contains("GB 内存"));
        assert!(summary.contains("逻辑核心"));
        assert!(summary.contains(hw.recommended_preset.label_zh()));
    }

    #[test]
    fn apply_preset_updates_all_four_profiles() {
        let mut s = AppSettings::default();

        s.apply_preset(PerformancePreset::Potato);
        assert_eq!(s.performance.quality, StageQualityPref::Low);
        assert_eq!(s.performance.target_fps, 60);
        assert!(s.performance.slim_effects);
        assert!(s.performance.low_power_gpu);
        assert!(s.performance.background_sleep);
        assert_eq!(s.memory.soft_limit_mb, 2560);
        assert_eq!(s.memory.hard_limit_mb, 4608);

        s.apply_preset(PerformancePreset::HighQuality);
        assert_eq!(s.performance.quality, StageQualityPref::High);
        assert_eq!(s.performance.target_fps, 60);
        assert!(!s.performance.slim_effects);
        assert!(!s.performance.low_power_gpu);
        assert!(s.game.full_battle_effects);
        assert_eq!(s.memory.soft_limit_mb, 4608);
        assert_eq!(s.memory.hard_limit_mb, 7680);

        s.apply_preset(PerformancePreset::HeadlessGrind);
        assert_eq!(s.performance.target_fps, 0);
        assert!(s.performance.headless_grind_0fps);
        assert_eq!(s.performance.background_fps, 0);
        assert_eq!(s.performance.quality, StageQualityPref::Low);
        assert_eq!(s.memory.hard_limit_mb, 3072);

        s.apply_preset(PerformancePreset::Balanced);
        assert_eq!(s.performance.target_fps, 60);
        assert_eq!(s.performance.quality, StageQualityPref::Medium);
        assert_eq!(s.memory.soft_limit_mb, 3584);
        assert_eq!(s.memory.hard_limit_mb, 6144);
    }

    #[test]
    fn apply_hardware_profile_sets_auto_tuned_flag_and_account_preset() {
        let mut s = AppSettings::default();
        let hw = HardwareProfile::from_specs(4096, 4);
        s.apply_hardware_profile(&hw);
        assert!(s.performance.hardware_auto_tuned);
        assert_eq!(s.performance.preset, PerformancePreset::Potato);
        assert_eq!(s.accounts[0].preferred_preset, PerformancePreset::Potato);
    }

    #[test]
    fn normalize_clamps_values_and_repairs_limits_and_accounts() {
        let mut s = AppSettings::default();
        s.performance.speed = 99;
        s.performance.target_fps = 999;
        s.performance.background_fps = 200;
        s.engine.width = 100;
        s.engine.height = 99_999;
        s.engine.swf_url = "   ".to_owned();
        s.engine.h5_url = "".to_owned();
        s.display.volume = f32::NAN;
        s.game.window_scale = 10;
        s.game.function_window_scale = 999;
        s.memory.soft_limit_mb = 2048;
        s.memory.hard_limit_mb = 1024;
        s.accounts.clear();
        s.active_account_id = "nonexistent".to_owned();

        s.normalize();

        assert_eq!(s.performance.speed, 10);
        assert_eq!(s.performance.target_fps, 120);
        assert_eq!(s.performance.background_fps, 60);
        assert_eq!(s.engine.width, 320);
        assert_eq!(s.engine.height, 4320);
        assert_eq!(s.engine.swf_url, DEFAULT_SWF_URL);
        assert_eq!(s.engine.h5_url, DEFAULT_H5_URL);
        assert!((s.display.volume - 0.8).abs() < 1e-6);
        assert_eq!(s.game.window_scale, 50);
        assert_eq!(s.game.function_window_scale, 300);
        assert_eq!(s.memory.hard_limit_mb, 2304);
        assert!(s.warnings.iter().any(|w| w.contains("hard_limit_mb")));
        assert!(s.accounts.iter().any(|a| a.id == "default"));
        assert_eq!(s.active_account_id, "default");
    }

    #[test]
    fn normalize_clamps_speed_zero_to_one() {
        let mut s = AppSettings::default();
        s.performance.speed = 0;
        s.normalize();
        assert_eq!(s.performance.speed, 1);
    }

    #[test]
    fn memory_byte_helpers_compute_expected_values() {
        let mut s = AppSettings::default();
        s.memory.soft_limit_mb = 1024;
        s.memory.hard_limit_mb = 1792;
        s.memory.job_headroom_mb = 512;
        s.memory.enable_job_limit = true;

        assert_eq!(s.soft_bytes(), 1024 * 1024 * 1024);
        assert_eq!(s.hard_bytes(), 1792 * 1024 * 1024);
        assert_eq!(s.job_limit_bytes(), Some((1792 + 512) * 1024 * 1024));

        s.memory.enable_job_limit = false;
        assert_eq!(s.job_limit_bytes(), None);
    }

    #[test]
    fn import_legacy_ini_preserves_full_v1_h5_config() {
        let ini = r#"
[engine]
engine_kind=h5
path=C:\Program Files\Google\Chrome\Application\chrome.exe
url=https://aoqi.100bt.com/h5/
base=http://aoqi.100bt.com/play/
referer=http://aoqi.100bt.com/play/play.html
width=1280
height=760
frame_rate=30
ruffle_no_gui=true
no_auto_login=true
h5_js_heap_mb=2048
h5_debug_port=9444
cookie=
extra_args=--no-sandbox

[memory]
poll_ms=1500
soft_limit_mb=3072
hard_limit_mb=4608
job_headroom_mb=1024
enable_job_limit=true
sustain_samples=4
grace_ms=25000
trim_interval_ms=40000
trim_on_soft=false
auto_restart=true
restart_cooldown_ms=5000
max_restarts=7
restart_window_ms=900000

[ui]
log_max_mb=16
memory_csv=false
"#;

        let mut s = AppSettings::default();
        s.import_legacy_ini(ini);

        assert!(s.warnings.is_empty(), "unexpected warnings: {:?}", s.warnings);
        assert_eq!(s.engine.backend, EngineBackendKind::H5Fallback);
        assert_eq!(
            s.engine.browser_path,
            r"C:\Program Files\Google\Chrome\Application\chrome.exe"
        );
        assert_eq!(s.engine.h5_url, "https://aoqi.100bt.com/h5/");
        assert_eq!(s.engine.width, 1280);
        assert_eq!(s.engine.height, 760);
        assert_eq!(s.performance.target_fps, 30);
        assert_eq!(s.engine.h5_js_heap_mb, 2048);
        assert_eq!(s.engine.h5_debug_port, 9444);
        assert_eq!(s.engine.extra_args, "--no-sandbox");
        assert_eq!(s.memory.soft_limit_mb, 3072);
        assert_eq!(s.memory.hard_limit_mb, 4608);
        assert_eq!(s.memory.job_headroom_mb, 1024);
        assert_eq!(s.memory.sustain_samples, 4);
        assert!(!s.memory.trim_on_soft);
        assert_eq!(s.memory.max_restarts, 7);
        assert_eq!(s.log_max_mb, 16);
        assert!(!s.memory_csv);
    }

    #[test]
    fn import_legacy_ini_warns_on_bad_values_and_ignores_plaintext_cookie() {
        let ini = "\u{feff}[engine]\nkind=auto\npath=engine\\ruffle.exe\nurl=http://aoqi.100bt.com/play/start~custom.swf\ncookie=secret_sid=123\nwidth=notanumber\n\n[memory]\nsoft_limit_mb=1200\nhard_limit_mb=900\nbadline_without_equals\n";

        let mut s = AppSettings::default();
        s.import_legacy_ini(ini);

        assert_eq!(s.engine.backend, EngineBackendKind::RustFlash);
        assert_eq!(s.engine.swf_url, "http://aoqi.100bt.com/play/start~custom.swf");
        assert_eq!(s.memory.soft_limit_mb, 1200);
        assert_eq!(s.memory.hard_limit_mb, 1456);
        assert!(s.warnings.iter().any(|w| w.contains("cookie")));
        assert!(s.warnings.iter().any(|w| w.contains("width")));
        assert!(s.warnings.iter().any(|w| w.contains("无法解析")));
        assert!(s.warnings.iter().any(|w| w.contains("hard_limit_mb")));
    }

    #[test]
    fn load_or_create_migrates_legacy_ini_and_saves_atomically() {
        let dir = temp_test_dir("migrate_ini");
        let paths = RuntimePaths::from_root(&dir);
        fs::write(
            &paths.legacy_ini_file,
            "[engine]\nkind=h5\nwidth=1440\nheight=900\n[memory]\nsoft_limit_mb=2048\nhard_limit_mb=3072\n",
        )
        .expect("write legacy config.ini");

        let (cfg, created) = AppSettings::load_or_create(&paths).expect("load_or_create first");
        assert!(created);
        assert!(paths.settings_file.exists());
        assert!(!dir.join("settings.toml.tmp").exists());
        assert!(cfg.performance.hardware_auto_tuned);
        assert_eq!(cfg.engine.backend, EngineBackendKind::H5Fallback);
        assert_eq!(cfg.engine.width, 1440);
        assert_eq!(cfg.memory.soft_limit_mb, 2048);
        assert_eq!(cfg.memory.hard_limit_mb, 3072);

        // Second call loads settings.toml directly without recreating.
        let (reloaded, created2) =
            AppSettings::load_or_create(&paths).expect("load_or_create second");
        assert!(!created2);
        assert_eq!(reloaded.engine.width, 1440);
        assert_eq!(reloaded.memory.hard_limit_mb, 3072);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_overwrites_existing_settings_atomically() {
        let dir = temp_test_dir("atomic_save");
        let paths = RuntimePaths::from_root(&dir);

        let mut cfg = AppSettings::default();
        cfg.save(&paths.settings_file).expect("initial save");
        assert!(!dir.join("settings.toml.tmp").exists());

        cfg.game.topmost = true;
        cfg.performance.speed = 6;
        cfg.save(&paths.settings_file).expect("overwrite save");
        assert!(!dir.join("settings.toml.tmp").exists());

        let (loaded, created) = AppSettings::load_or_create(&paths).expect("reload");
        assert!(!created);
        assert!(loaded.game.topmost);
        assert_eq!(loaded.performance.speed, 6);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_mypura_json_imports_all_six_groups_and_ignores_secrets() {
        let json = r#"{
            "token": "SUPER_SECRET_TOKEN",
            "cookies": [{"name": "sid", "value": "secret"}],
            "password": "do_not_import",
            "accounts": [{"username": "u", "password": "p"}],
            "battle_mode": 2,
            "auto_recovery": true,
            "restore": true,
            "auto_elite": true,
            "sync_evolved_packages": false,
            "rare_reminder": false,
            "window_scale": 1.25,
            "topmost": true,
            "confirm_close": false,
            "model_battle": true,
            "model_bag": true,
            "backpack_hd": true,
            "ranking": 2,
            "card_surface": 4,
            "user_skin": 7,
            "poster_path": "poster.png",
            "background_path": "bg.png",
            "full_battle_effects": true,
            "wheel_adjust_controls": false,
            "function_window_scale": 110,
            "model_rules": [{"source_id": 2582, "target_id": 4999}],
            "bag_transmog_rules": {"3001": 5012},
            "quality": "high",
            "fps": 45,
            "speed": 4,
            "slim_effects": false,
            "theme": "light",
            "muted": true,
            "volume": 65,
            "enhance": true,
            "frame_interp": 2,
            "panel_tab": "daily",
            "sidebar_collapsed": true,
            "hide_launcher_windows_on_capture": true,
            "pet": { "enabled": true, "scale": 1.5 },
            "daily_preset": {
                "items": ["rewards", "sign", "fossilGet", "duel", "starGift", "assist"],
                "count": 5,
                "farm": 2,
                "ride": 3,
                "training": 4,
                "arena": 8,
                "classic": 2,
                "legend": 2,
                "mine": false,
                "beast_choice": 2,
                "ratio": [10, 20, 30, 40]
            },
            "queue": {
                "stages": [
                    {
                        "name": "活动刷关",
                        "action": "preset",
                        "target": "event_boss",
                        "repeat": 10,
                        "stop_on_win": true,
                        "recorded_ext": "ChallengeExtensionV2",
                        "recorded_cmd": "1024_1"
                    }
                ],
                "headless": true,
                "notify": false,
                "speak": true,
                "warned": true,
                "auto_ride_charge": true,
                "hospital_heal": true
            },
            "strategy": {
                "last_type": "arena",
                "last_name": "破阵一队",
                "sort": 2,
                "exclusions": ["pet_a", "pet_b"],
                "auto_save_matched_replays": false
            }
        }"#;

        let mut s = AppSettings::default();
        let count = s.import_mypura_json(json).expect("import mypura json");
        assert_eq!(count, 6);

        assert_eq!(s.game.battle_mode, BattleMode::UltraFast);
        assert!(s.game.auto_recovery);
        assert!(s.game.restore);
        assert!(s.game.auto_elite);
        assert!(!s.game.sync_evolved_packages);
        assert!(!s.game.rare_reminder);
        assert_eq!(s.game.window_scale, 125);
        assert!(s.game.topmost);
        assert!(!s.game.confirm_close);
        assert!(s.game.model_battle);
        assert!(s.game.model_bag);
        assert!(s.game.backpack_hd);
        assert_eq!(s.game.ranking, 2);
        assert_eq!(s.game.card_surface, 4);
        assert_eq!(s.game.user_skin, 7);
        assert_eq!(s.game.poster_path, "poster.png");
        assert_eq!(s.game.background_path, "bg.png");
        assert!(s.game.full_battle_effects);
        assert!(!s.game.wheel_adjust_controls);
        assert_eq!(s.game.function_window_scale, 110);

        assert_eq!(s.performance.quality, StageQualityPref::High);
        assert_eq!(s.performance.target_fps, 45);
        assert_eq!(s.performance.speed, 4);
        assert!(!s.performance.slim_effects);

        assert_eq!(s.display.theme, ThemeKind::DaylightSilk);
        assert!(s.display.muted);
        assert!((s.display.volume - 0.65).abs() < 1e-5);
        assert!(s.display.enhance);
        assert_eq!(s.display.frame_interp, 2);
        assert_eq!(s.display.panel_tab, PanelTab::Daily);
        assert!(s.display.sidebar_collapsed);
        assert!(s.display.hide_launcher_windows_on_capture);
        assert!(s.display.pet_enabled);
        assert_eq!(s.display.pet_scale_percent, 150);

        assert_eq!(s.game.model_rules.len(), 1);
        assert_eq!(s.game.model_rules[0].source_id, 2582);
        assert_eq!(s.game.model_rules[0].target_id, 4999);
        assert_eq!(s.game.bag_transmog_rules.len(), 1);
        assert_eq!(s.game.bag_transmog_rules[0].source_id, 3001);
        assert_eq!(s.game.bag_transmog_rules[0].target_id, 5012);

        assert_eq!(
            s.daily_preset.items,
            vec![
                DailyItemId::Rewards,
                DailyItemId::Sign,
                DailyItemId::FossilGet,
                DailyItemId::Duel,
                DailyItemId::StarGift,
                DailyItemId::Assist,
            ]
        );
        assert_eq!(s.daily_preset.count, 5);
        assert_eq!(s.daily_preset.arena, 8);
        assert!(!s.daily_preset.mine);
        assert_eq!(s.daily_preset.beast_choice, 2);
        assert_eq!(s.daily_preset.ratio, [10, 20, 30, 40]);

        assert_eq!(s.queue.stages.len(), 1);
        assert_eq!(s.queue.stages[0].action, GrindAction::Preset);
        assert_eq!(s.queue.stages[0].target_code, "event_boss");
        assert_eq!(s.queue.stages[0].repeat, 10);
        assert!(s.queue.stages[0].stop_on_win);
        assert_eq!(
            s.queue.stages[0].recorded_ext.as_deref(),
            Some("ChallengeExtensionV2")
        );
        assert_eq!(s.queue.stages[0].recorded_cmd.as_deref(), Some("1024_1"));
        assert!(s.queue.headless);
        assert!(!s.queue.notify);
        assert!(s.queue.speak);
        assert!(s.queue.warned);
        assert!(s.queue.auto_ride_charge);
        assert!(s.queue.hospital_heal);

        assert_eq!(s.strategy.last_type.as_deref(), Some("arena"));
        assert_eq!(s.strategy.last_name, "破阵一队");
        assert_eq!(s.strategy.sort, 2);
        assert_eq!(s.strategy.exclusions, vec!["pet_a", "pet_b"]);
        assert!(!s.strategy.auto_save_matched_replays);

        // Secret accounts list was ignored; only default account remains.
        assert_eq!(s.accounts.len(), 1);
        assert_eq!(s.accounts[0].id, "default");
    }

    #[test]
    fn import_mypura_json_supports_daily_items_bool_map_and_rejects_invalid_json() {
        let mut s = AppSettings::default();
        let count = s
            .import_mypura_json(
                r#"{"daily_preset": {"items": {"tree": true, "hunt": false, "wheel": true}}}"#,
            )
            .expect("import map format");
        assert_eq!(count, 1);
        assert_eq!(
            s.daily_preset.items,
            vec![DailyItemId::Tree, DailyItemId::Wheel]
        );

        assert!(s.import_mypura_json("not valid json").is_err());
        assert!(s.import_mypura_json("[1, 2, 3]").is_err());
    }

    #[test]
    fn split_args_handles_quotes_escapes_and_whitespace() {
        assert_eq!(
            AppSettings::split_args(r#"--foo "bar baz" --x=1 'q q' "a\"b\\c""#),
            vec!["--foo", "bar baz", "--x=1", "q q", r#"a"b\c"#]
        );
        assert!(split_args("   \t\n  ").is_empty());
        assert_eq!(split_args(r#""""#), vec![""]);
    }

    #[test]
    fn h5_browser_args_builds_isolated_profile_and_appends_extra_args() {
        let mut s = AppSettings::default();
        s.engine.h5_url = "https://aoqi.100bt.com/h5/".to_owned();
        s.engine.width = 1280;
        s.engine.height = 760;
        s.engine.h5_js_heap_mb = 1024;
        s.engine.h5_debug_port = 9555;
        s.engine.extra_args = r#"--no-sandbox --proxy-server="http://127.0.0.1:8080""#.to_owned();

        let paths = RuntimePaths::from_root(r"E:\sample root");
        let args = s.h5_browser_args(&paths);

        assert!(args.iter().any(|a| a == "--app=https://aoqi.100bt.com/h5/"));
        assert!(args
            .iter()
            .any(|a| a == r"--user-data-dir=E:\sample root\data\h5\profile"));
        assert!(args.iter().any(|a| a == "--window-size=1280,760"));
        assert!(args
            .iter()
            .any(|a| a == "--js-flags=--max-old-space-size=1024"));
        assert!(args.iter().any(|a| a == "--remote-debugging-port=9555"));
        assert!(args.iter().any(|a| a == "--no-sandbox"));
        assert!(args
            .iter()
            .any(|a| a == "--proxy-server=http://127.0.0.1:8080"));
    }

    #[test]
    fn runtime_paths_isolates_accounts_and_prevents_path_traversal() {
        let paths = RuntimePaths::from_root(r"E:\aoqi-root");
        assert_eq!(paths.settings_file, PathBuf::from(r"E:\aoqi-root\settings.toml"));
        assert_eq!(paths.legacy_ini_file, PathBuf::from(r"E:\aoqi-root\config.ini"));
        assert_eq!(paths.logs_dir, PathBuf::from(r"E:\aoqi-root\logs"));
        assert_eq!(paths.data_dir, PathBuf::from(r"E:\aoqi-root\data"));
        assert_eq!(paths.cache_dir, PathBuf::from(r"E:\aoqi-root\data\cache"));
        assert_eq!(paths.replays_dir, PathBuf::from(r"E:\aoqi-root\data\replays"));
        assert_eq!(paths.profiles_dir, PathBuf::from(r"E:\aoqi-root\data\profiles"));
        assert_eq!(
            paths.h5_profile_dir(),
            PathBuf::from(r"E:\aoqi-root\data\h5\profile")
        );

        let acc_a = paths.account_profile_dir("main_1");
        let acc_b = paths.account_profile_dir("alt-2");
        assert_ne!(acc_a, acc_b);
        assert_eq!(acc_a, PathBuf::from(r"E:\aoqi-root\data\profiles\main_1"));
        assert_eq!(
            paths.account_save_dir("main_1"),
            PathBuf::from(r"E:\aoqi-root\data\profiles\main_1\save")
        );
        assert_eq!(
            paths.account_cache_dir("main_1"),
            PathBuf::from(r"E:\aoqi-root\data\profiles\main_1\cache")
        );

        // Traversal characters are sanitized inside profiles_dir.
        let escaped = paths.account_profile_dir("../../etc/passwd");
        assert!(escaped.starts_with(&paths.profiles_dir));
        assert_eq!(paths.account_profile_dir("..."), paths.profiles_dir.join("default"));

        // Relative vs absolute path resolution.
        assert_eq!(
            paths.resolve_path("assets/bg.png"),
            PathBuf::from(r"E:\aoqi-root\assets/bg.png")
        );
        assert_eq!(
            paths.resolve_path(r"C:\abs\file.bin"),
            PathBuf::from(r"C:\abs\file.bin")
        );
    }

    #[test]
    fn runtime_paths_discover_prefers_explicit_root_and_binary_paths() {
        let dir = temp_test_dir("discover");
        let discovered = RuntimePaths::discover(Some(dir.clone())).expect("discover explicit");
        assert_eq!(discovered.root, dir);

        let client_path = discovered.client_exe_path();
        let mock_path = discovered.mock_engine_path();
        assert!(client_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("aoqi-client"));
        assert!(mock_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("aoqi-mock-engine"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_or_create_fresh_first_run_auto_tunes_hardware() {
        let dir = temp_test_dir("fresh_first_run");
        let paths = RuntimePaths::from_root(&dir);

        let (cfg, created) = AppSettings::load_or_create(&paths).expect("fresh load_or_create");
        assert!(created);
        assert!(paths.settings_file.exists());
        assert!(cfg.performance.hardware_auto_tuned);
        assert_eq!(cfg.active_account_id, "default");
        assert!(cfg.accounts.iter().any(|a| a.id == "default"));

        let expected = HardwareProfile::detect().recommended_preset;
        assert_eq!(cfg.performance.preset, expected);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_toml_fills_missing_fields_from_defaults() {
        let dir = temp_test_dir("partial_toml");
        let paths = RuntimePaths::from_root(&dir);
        fs::write(
            &paths.settings_file,
            "\u{feff}cache_max_mb = 256\n\n[performance]\nspeed = 7\n",
        )
        .expect("write partial settings.toml");

        let (cfg, created) = AppSettings::load_or_create(&paths).expect("load partial toml");
        assert!(!created);
        assert_eq!(cfg.cache_max_mb, 256);
        assert_eq!(cfg.performance.speed, 7);
        assert_eq!(cfg.engine.swf_url, DEFAULT_SWF_URL);
        assert_eq!(cfg.memory.soft_limit_mb, 1024);
        assert_eq!(cfg.active_account_id, "default");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_legacy_ini_auto_detects_edge_and_mock_and_ensure_base_dirs() {
        let mut s = AppSettings::default();
        s.import_legacy_ini(
            "[engine]\nkind=auto\npath=C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe\n",
        );
        assert_eq!(s.engine.backend, EngineBackendKind::H5Fallback);
        assert_eq!(
            s.engine.browser_path,
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
        );

        let mut s_mock = AppSettings::default();
        s_mock.import_legacy_ini("[engine]\nkind=mock\n");
        assert_eq!(s_mock.engine.backend, EngineBackendKind::Mock);

        let dir = temp_test_dir("base_dirs");
        let paths = RuntimePaths::from_root(&dir);
        paths.ensure_base_dirs().expect("ensure_base_dirs");
        assert!(paths.logs_dir.is_dir());
        assert!(paths.data_dir.is_dir());
        assert!(paths.cache_dir.is_dir());
        assert!(paths.replays_dir.is_dir());
        assert!(paths.profiles_dir.is_dir());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gpu_classifier_covers_intel_amd_nvidia_and_software_accurately() {
        use aoqi_protocol::{DisplaySpec, FrameRateTarget, GpuClass, GpuInfoSummary, GpuTier, GpuVendor, ResolutionTarget};

        // Intel iGPUs & Arc dGPUs
        assert_eq!(
            classify_gpu(0x8086, GpuClass::Integrated, "Intel(R) HD Graphics 620"),
            (GpuVendor::Intel, GpuTier::EntryIgpu)
        );
        assert_eq!(
            classify_gpu(0x8086, GpuClass::Integrated, "Intel(R) UHD Graphics 630"),
            (GpuVendor::Intel, GpuTier::EntryIgpu)
        );
        assert_eq!(
            classify_gpu(0x8086, GpuClass::Integrated, "Intel(R) UHD Graphics 770"),
            (GpuVendor::Intel, GpuTier::MainstreamIgpu)
        );
        assert_eq!(
            classify_gpu(0x8086, GpuClass::Integrated, "Intel(R) Iris(R) Xe Graphics"),
            (GpuVendor::Intel, GpuTier::MainstreamIgpu)
        );
        assert_eq!(
            classify_gpu(0x8086, GpuClass::Integrated, "Intel(R) Arc(TM) 140V GPU"),
            (GpuVendor::Intel, GpuTier::HighIgpuOrEntryDgpu)
        );
        assert_eq!(
            classify_gpu(0x8086, GpuClass::Discrete, "Intel(R) Arc(TM) B580 Graphics"),
            (GpuVendor::Intel, GpuTier::MidHighDgpu)
        );

        // AMD iGPUs & RX dGPUs
        assert_eq!(
            classify_gpu(0x1002, GpuClass::Integrated, "AMD Radeon(TM) Vega 3 Graphics"),
            (GpuVendor::Amd, GpuTier::EntryIgpu)
        );
        assert_eq!(
            classify_gpu(0x1002, GpuClass::Integrated, "AMD Radeon(TM) 610M"),
            (GpuVendor::Amd, GpuTier::MainstreamIgpu)
        );
        assert_eq!(
            classify_gpu(0x1002, GpuClass::Integrated, "AMD Radeon(TM) 780M Graphics"),
            (GpuVendor::Amd, GpuTier::HighIgpuOrEntryDgpu)
        );
        assert_eq!(
            classify_gpu(0x1002, GpuClass::Discrete, "AMD Radeon RX 7800 XT"),
            (GpuVendor::Amd, GpuTier::MidHighDgpu)
        );
        assert_eq!(
            classify_gpu(0x1002, GpuClass::Discrete, "AMD Radeon RX 9070 XT"),
            (GpuVendor::Amd, GpuTier::FlagshipDgpu)
        );

        // NVIDIA GTX/RTX & Software fallback
        assert_eq!(
            classify_gpu(0x10DE, GpuClass::Discrete, "NVIDIA GeForce GTX 1650"),
            (GpuVendor::Nvidia, GpuTier::HighIgpuOrEntryDgpu)
        );
        assert_eq!(
            classify_gpu(0x10DE, GpuClass::Discrete, "NVIDIA GeForce RTX 5070 Laptop GPU"),
            (GpuVendor::Nvidia, GpuTier::MidHighDgpu)
        );
        assert_eq!(
            classify_gpu(0x10DE, GpuClass::Discrete, "NVIDIA GeForce RTX 5090"),
            (GpuVendor::Nvidia, GpuTier::FlagshipDgpu)
        );
        assert_eq!(
            classify_gpu(0x1414, GpuClass::Cpu, "Microsoft Basic Render Driver"),
            (GpuVendor::Software, GpuTier::Software)
        );

        // End-to-end HardwareProfile recommendations across low/mid/high machines:
        let mon_1080_60 = DisplaySpec { width: 1920, height: 1080, refresh_hz: 60 };
        let mon_2k_144 = DisplaySpec { width: 2560, height: 1440, refresh_hz: 144 };
        let mon_4k_120 = DisplaySpec { width: 3840, height: 2160, refresh_hz: 120 };

        // 1. Old Intel UHD 620 laptop (8 GB / 4 cores) -> Potato 720P @ 30 FPS
        let intel_old = HardwareProfile::with_gpu_and_display(
            8_192,
            4,
            GpuInfoSummary {
                vendor: GpuVendor::Intel,
                class: GpuClass::Integrated,
                tier: GpuTier::EntryIgpu,
                vendor_id: 0x8086,
                name: "Intel(R) UHD Graphics 620".to_owned(),
                backend: "Vulkan".to_owned(),
            },
            mon_1080_60,
        );
        assert_eq!(intel_old.recommended_preset, PerformancePreset::Potato);
        assert_eq!(intel_old.recommended_resolution, ResolutionTarget::P720);
        assert_eq!(intel_old.recommended_fps, FrameRateTarget::Fps30);

        // 2. Modern AMD 610M / Intel Iris Xe (16 GB / 12 cores on 2K 144Hz panel) -> Balanced 1080P @ 60 FPS
        let amd_610m = HardwareProfile::with_gpu_and_display(
            16_384,
            12,
            GpuInfoSummary {
                vendor: GpuVendor::Amd,
                class: GpuClass::Integrated,
                tier: GpuTier::MainstreamIgpu,
                vendor_id: 0x1002,
                name: "AMD Radeon(TM) 610M".to_owned(),
                backend: "Vulkan".to_owned(),
            },
            mon_2k_144,
        );
        assert_eq!(amd_610m.recommended_preset, PerformancePreset::Balanced);
        assert_eq!(amd_610m.recommended_resolution, ResolutionTarget::P1080);
        assert_eq!(amd_610m.recommended_fps, FrameRateTarget::Fps60);
        assert_eq!(amd_610m.recommended_quality, StageQualityPref::Low);

        // 3. AMD 780M high-end iGPU (32 GB / 16 cores on 2K 144Hz) -> Balanced 1440P @ 90 FPS
        let amd_780m = HardwareProfile::with_gpu_and_display(
            32_768,
            16,
            GpuInfoSummary {
                vendor: GpuVendor::Amd,
                class: GpuClass::Integrated,
                tier: GpuTier::HighIgpuOrEntryDgpu,
                vendor_id: 0x1002,
                name: "AMD Radeon(TM) 780M".to_owned(),
                backend: "Vulkan".to_owned(),
            },
            mon_2k_144,
        );
        assert_eq!(amd_780m.recommended_resolution, ResolutionTarget::P1440);
        assert_eq!(amd_780m.recommended_fps, FrameRateTarget::Fps90);

        // 4. RTX 5070 dGPU on 4K 120Hz display -> HighQuality 4K @ 120 FPS (2x MSAA for VRAM balance)
        let rtx_4k = HardwareProfile::with_gpu_and_display(
            32_768,
            16,
            GpuInfoSummary {
                vendor: GpuVendor::Nvidia,
                class: GpuClass::Discrete,
                tier: GpuTier::MidHighDgpu,
                vendor_id: 0x10DE,
                name: "NVIDIA GeForce RTX 5070 Laptop GPU".to_owned(),
                backend: "Vulkan".to_owned(),
            },
            mon_4k_120,
        );
        assert_eq!(rtx_4k.recommended_preset, PerformancePreset::HighQuality);
        assert_eq!(rtx_4k.recommended_resolution, ResolutionTarget::P2160);
        assert_eq!(rtx_4k.recommended_fps, FrameRateTarget::Fps120);
        assert_eq!(rtx_4k.recommended_quality, StageQualityPref::Medium);
        assert_eq!(rtx_4k.recommended_frame_interp, 1);

        // 5. Partial TOML backwards compatibility for Wave 20 fields
        let mut s = AppSettings::default();
        s.apply_hardware_profile(&rtx_4k);
        assert_eq!(s.performance.resolution, ResolutionTarget::Auto);
        assert_eq!(s.performance.fps_target, FrameRateTarget::Auto);
        assert_eq!(s.performance.target_fps, 120);
        assert!(s.performance.auto_adapt);
        assert!(s.performance.automation_eco_throttle);
    }
}
