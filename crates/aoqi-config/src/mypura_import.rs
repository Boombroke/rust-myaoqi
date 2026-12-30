//! Non-secret settings importer for MyPura 2.0.1 `settings.json` files.
//!
//! Imports gameplay, performance, display, `daily_preset`, `queue`, and
//! `strategy` fields while strictly ignoring any credentials, cookies, tokens,
//! or account secrets.

use aoqi_protocol::{
    BattleMode, DailyItemId, GraphicsBackendPref, GrindAction, ModelTransmogRule, PanelTab,
    PerformancePreset, QueueStage, QueueStopCondition, StageQualityPref, ThemeKind,
};
use serde_json::{Map, Value};

use crate::settings::AppSettings;

/// Keys known to hold secrets or session material; never read or imported.
const SENSITIVE_KEYS: &[&str] = &[
    "token",
    "tokens",
    "access_token",
    "refresh_token",
    "cookie",
    "cookies",
    "password",
    "passwd",
    "secret",
    "secrets",
    "auth",
    "session",
    "sessions",
    "credential",
    "credentials",
    "api_key",
    "accounts",
    "myapi",
    "login_state",
];

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SENSITIVE_KEYS.iter().any(|&s| lower == s || lower.contains("token") || lower.contains("cookie") || lower.contains("password") || lower.contains("secret"))
}

/// Import non-secret settings from a MyPura `settings.json` document.
///
/// Returns the number of logical configuration groups imported (up to 6:
/// `game`, `performance`, `display`, `daily_preset`, `queue`, `strategy`).
/// Sensitive fields such as cookies, tokens, passwords, and account secrets
/// are unconditionally ignored.
pub fn import_mypura_json(settings: &mut AppSettings, json_text: &str) -> Result<usize, String> {
    let cleaned = json_text.trim_start_matches('\u{feff}');
    let parsed: Value =
        serde_json::from_str(cleaned).map_err(|e| format!("无法解析 MyPura JSON 配置: {e}"))?;
    let root = parsed
        .as_object()
        .ok_or_else(|| "MyPura settings.json 顶层必须是 JSON 对象".to_owned())?;

    // Build a sanitized shallow view that strips sensitive keys at top level.
    let safe_root: Map<String, Value> = root
        .iter()
        .filter(|(k, _)| !is_sensitive_key(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    let mut groups_imported = 0usize;

    if import_game_group(settings, &safe_root) {
        groups_imported += 1;
    }
    if import_performance_group(settings, &safe_root) {
        groups_imported += 1;
    }
    if import_display_group(settings, &safe_root) {
        groups_imported += 1;
    }
    if let Some(daily_obj) = safe_root.get("daily_preset").and_then(Value::as_object) {
        if import_daily_preset(settings, daily_obj) {
            groups_imported += 1;
        }
    }
    if let Some(queue_obj) = safe_root.get("queue").and_then(Value::as_object) {
        if import_queue(settings, queue_obj) {
            groups_imported += 1;
        }
    }
    if import_strategy_group(settings, &safe_root) {
        groups_imported += 1;
    }

    settings.normalize();
    Ok(groups_imported)
}

fn import_game_group(settings: &mut AppSettings, root: &Map<String, Value>) -> bool {
    let mut changed = false;
    let sources: Vec<&Map<String, Value>> = match root.get("game").and_then(Value::as_object) {
        Some(sub) => vec![root, sub],
        None => vec![root],
    };

    for map in sources {
        if let Some(v) = map.get("battle_mode").and_then(parse_battle_mode) {
            settings.game.battle_mode = v;
            changed = true;
        }
        if let Some(v) = map.get("auto_recovery").and_then(Value::as_bool) {
            settings.game.auto_recovery = v;
            changed = true;
        }
        if let Some(v) = map.get("restore").and_then(Value::as_bool) {
            settings.game.restore = v;
            changed = true;
        }
        if let Some(v) = map.get("auto_elite").and_then(Value::as_bool) {
            settings.game.auto_elite = v;
            changed = true;
        }
        if let Some(v) = map.get("sync_evolved_packages").and_then(Value::as_bool) {
            settings.game.sync_evolved_packages = v;
            changed = true;
        }
        if let Some(v) = map.get("rare_reminder").and_then(Value::as_bool) {
            settings.game.rare_reminder = v;
            changed = true;
        }
        if let Some(v) = map.get("window_scale").and_then(parse_scale_percent) {
            settings.game.window_scale = v;
            changed = true;
        }
        if let Some(v) = map
            .get("topmost")
            .or_else(|| map.get("always_on_top"))
            .and_then(Value::as_bool)
        {
            settings.game.topmost = v;
            changed = true;
        }
        if let Some(v) = map.get("confirm_close").and_then(Value::as_bool) {
            settings.game.confirm_close = v;
            changed = true;
        }
        if let Some(v) = map.get("model_battle").and_then(Value::as_bool) {
            settings.game.model_battle = v;
            changed = true;
        }
        if let Some(v) = map.get("model_bag").and_then(Value::as_bool) {
            settings.game.model_bag = v;
            changed = true;
        }
        if let Some(v) = map.get("backpack_hd").and_then(Value::as_bool) {
            settings.game.backpack_hd = v;
            changed = true;
        }
        if let Some(v) = map.get("ranking").and_then(Value::as_i64) {
            settings.game.ranking = v as i32;
            changed = true;
        }
        if let Some(v) = map.get("card_surface").and_then(Value::as_i64) {
            settings.game.card_surface = v as i32;
            changed = true;
        }
        if let Some(v) = map.get("user_skin").and_then(Value::as_i64) {
            settings.game.user_skin = v as i32;
            changed = true;
        }
        if let Some(v) = map.get("poster_path").and_then(Value::as_str) {
            settings.game.poster_path = v.to_owned();
            changed = true;
        }
        if let Some(v) = map.get("background_path").and_then(Value::as_str) {
            settings.game.background_path = v.to_owned();
            changed = true;
        }
        if let Some(v) = map.get("full_battle_effects").and_then(Value::as_bool) {
            settings.game.full_battle_effects = v;
            changed = true;
        }
        if let Some(v) = map.get("wheel_adjust_controls").and_then(Value::as_bool) {
            settings.game.wheel_adjust_controls = v;
            changed = true;
        }
        if let Some(v) = map
            .get("function_window_scale")
            .and_then(parse_scale_percent)
        {
            settings.game.function_window_scale = v;
            changed = true;
        }
        if let Some(v) = map.get("model_rules") {
            if let Some(rules) = parse_model_rules(v) {
                settings.game.model_rules = rules;
                changed = true;
            }
        }
        if let Some(v) = map.get("bag_transmog_rules") {
            if let Some(rules) = parse_model_rules(v) {
                settings.game.bag_transmog_rules = rules;
                changed = true;
            }
        }
    }

    changed
}

fn import_performance_group(settings: &mut AppSettings, root: &Map<String, Value>) -> bool {
    let mut changed = false;
    let mut sources: Vec<&Map<String, Value>> = vec![root];
    if let Some(sub) = root.get("game").and_then(Value::as_object) {
        sources.push(sub);
    }
    if let Some(sub) = root.get("performance").and_then(Value::as_object) {
        sources.push(sub);
    }

    for map in sources {
        if let Some(v) = map.get("preset").and_then(parse_preset) {
            settings.performance.preset = v;
            changed = true;
        }
        if let Some(v) = map.get("graphics_backend").and_then(parse_graphics_backend) {
            settings.performance.graphics_backend = v;
            changed = true;
        }
        if let Some(v) = map.get("quality").and_then(parse_stage_quality) {
            settings.performance.quality = v;
            changed = true;
        }
        if let Some(v) = map
            .get("target_fps")
            .or_else(|| map.get("frame_rate"))
            .or_else(|| map.get("fps"))
            .and_then(Value::as_u64)
        {
            settings.performance.target_fps = v.min(u32::MAX as u64) as u32;
            changed = true;
        }
        if let Some(v) = map.get("speed").and_then(Value::as_u64) {
            settings.performance.speed = v.min(u8::MAX as u64) as u8;
            changed = true;
        }
        if let Some(v) = map.get("slim_effects").and_then(Value::as_bool) {
            settings.performance.slim_effects = v;
            changed = true;
        }
        if let Some(v) = map.get("background_sleep").and_then(Value::as_bool) {
            settings.performance.background_sleep = v;
            changed = true;
        }
        if let Some(v) = map.get("background_fps").and_then(Value::as_u64) {
            settings.performance.background_fps = v.min(u32::MAX as u64) as u32;
            changed = true;
        }
        if let Some(v) = map.get("headless_grind_0fps").and_then(Value::as_bool) {
            settings.performance.headless_grind_0fps = v;
            changed = true;
        }
        if let Some(v) = map.get("low_power_gpu").and_then(Value::as_bool) {
            settings.performance.low_power_gpu = v;
            changed = true;
        }
        if let Some(v) = map.get("gc_interval_secs").and_then(Value::as_u64) {
            settings.performance.gc_interval_secs = v;
            changed = true;
        }
    }

    changed
}

fn import_display_group(settings: &mut AppSettings, root: &Map<String, Value>) -> bool {
    let mut changed = false;
    let mut sources: Vec<&Map<String, Value>> = vec![root];
    if let Some(sub) = root.get("display").and_then(Value::as_object) {
        sources.push(sub);
    }

    for map in sources {
        if let Some(v) = map.get("theme").and_then(parse_theme) {
            settings.display.theme = v;
            changed = true;
        }
        if let Some(v) = map
            .get("muted")
            .or_else(|| map.get("mute"))
            .and_then(Value::as_bool)
        {
            settings.display.muted = v;
            changed = true;
        }
        if let Some(v) = map.get("volume").and_then(Value::as_f64) {
            let norm = if v > 1.0 && v <= 100.0 { v / 100.0 } else { v };
            settings.display.volume = norm as f32;
            changed = true;
        }
        if let Some(v) = map.get("enhance").and_then(Value::as_bool) {
            settings.display.enhance = v;
            changed = true;
        }
        if let Some(v) = map.get("frame_interp").and_then(Value::as_i64) {
            settings.display.frame_interp = v as i32;
            changed = true;
        }
        if let Some(v) = map.get("panel_tab").and_then(parse_panel_tab) {
            settings.display.panel_tab = v;
            changed = true;
        }
        if let Some(v) = map.get("sidebar_collapsed").and_then(Value::as_bool) {
            settings.display.sidebar_collapsed = v;
            changed = true;
        }
        if let Some(v) = map
            .get("hide_launcher_windows_on_capture")
            .and_then(Value::as_bool)
        {
            settings.display.hide_launcher_windows_on_capture = v;
            changed = true;
        }
        if let Some(v) = map.get("pet_enabled").and_then(Value::as_bool) {
            settings.display.pet_enabled = v;
            changed = true;
        }
        if let Some(v) = map
            .get("pet_scale_percent")
            .and_then(parse_scale_percent)
        {
            settings.display.pet_scale_percent = v;
            changed = true;
        }
    }

    if let Some(pet) = root.get("pet").and_then(Value::as_object) {
        if let Some(v) = pet.get("enabled").and_then(Value::as_bool) {
            settings.display.pet_enabled = v;
            changed = true;
        }
        if let Some(v) = pet
            .get("scale_percent")
            .or_else(|| pet.get("scale"))
            .and_then(parse_scale_percent)
        {
            settings.display.pet_scale_percent = v;
            changed = true;
        }
    }

    changed
}

fn import_daily_preset(settings: &mut AppSettings, map: &Map<String, Value>) -> bool {
    let mut changed = false;

    if let Some(items_val) = map.get("items") {
        if let Some(arr) = items_val.as_array() {
            let parsed: Vec<DailyItemId> = arr
                .iter()
                .filter_map(Value::as_str)
                .filter_map(DailyItemId::from_key)
                .collect();
            settings.daily_preset.items = parsed;
            changed = true;
        } else if let Some(obj) = items_val.as_object() {
            let mut parsed = Vec::new();
            for item in DailyItemId::ALL {
                if obj.get(item.key()).and_then(Value::as_bool).unwrap_or(false) {
                    parsed.push(item);
                }
            }
            settings.daily_preset.items = parsed;
            changed = true;
        }
    }

    if let Some(v) = map.get("count").and_then(Value::as_u64) {
        settings.daily_preset.count = v as u32;
        changed = true;
    }
    if let Some(v) = map.get("farm").and_then(Value::as_u64) {
        settings.daily_preset.farm = v as u32;
        changed = true;
    }
    if let Some(v) = map.get("ride").and_then(Value::as_u64) {
        settings.daily_preset.ride = v as u32;
        changed = true;
    }
    if let Some(v) = map.get("training").and_then(Value::as_u64) {
        settings.daily_preset.training = v as u32;
        changed = true;
    }
    if let Some(v) = map.get("arena").and_then(Value::as_u64) {
        settings.daily_preset.arena = v as u32;
        changed = true;
    }
    if let Some(v) = map.get("classic").and_then(Value::as_u64) {
        settings.daily_preset.classic = v as u32;
        changed = true;
    }
    if let Some(v) = map.get("legend").and_then(Value::as_u64) {
        settings.daily_preset.legend = v as u32;
        changed = true;
    }
    if let Some(v) = map.get("mine").and_then(Value::as_bool) {
        settings.daily_preset.mine = v;
        changed = true;
    }
    if let Some(v) = map
        .get("beast_choice")
        .or_else(|| map.get("beast"))
        .and_then(Value::as_u64)
    {
        settings.daily_preset.beast_choice = (v as u8).min(3);
        changed = true;
    }
    if let Some(arr) = map.get("ratio").and_then(Value::as_array) {
        if arr.len() == 4 && arr.iter().all(|v| v.as_u64().is_some()) {
            settings.daily_preset.ratio = [
                arr[0].as_u64().unwrap_or(25) as u32,
                arr[1].as_u64().unwrap_or(25) as u32,
                arr[2].as_u64().unwrap_or(25) as u32,
                arr[3].as_u64().unwrap_or(25) as u32,
            ];
            changed = true;
        }
    }

    changed
}

fn import_queue(settings: &mut AppSettings, map: &Map<String, Value>) -> bool {
    let mut changed = false;

    if let Some(arr) = map.get("stages").and_then(Value::as_array) {
        let mut stages = Vec::new();
        for (idx, item) in arr.iter().enumerate() {
            if let Ok(exact) = serde_json::from_value::<QueueStage>(item.clone()) {
                stages.push(exact);
            } else if let Some(obj) = item.as_object() {
                let target_code = obj
                    .get("target_code")
                    .or_else(|| obj.get("target"))
                    .or_else(|| obj.get("code"))
                    .and_then(Value::as_str)
                    .unwrap_or("custom")
                    .to_owned();
                let name = obj
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(&target_code)
                    .to_owned();
                let action = obj
                    .get("action")
                    .and_then(Value::as_str)
                    .and_then(parse_grind_action)
                    .unwrap_or(GrindAction::Run);
                let mut stage = QueueStage::new(name, action, target_code);
                if let Some(id) = obj.get("id").and_then(Value::as_str) {
                    stage.id = id.to_owned();
                } else {
                    stage.id = format!("imported-stage-{}", idx + 1);
                }
                if let Some(r) = obj.get("repeat").and_then(Value::as_u64) {
                    stage.repeat = r as u32;
                }
                if let Some(mf) = obj.get("max_failures").and_then(Value::as_u64) {
                    stage.max_failures = mf as u32;
                }
                if let Some(cd) = obj.get("cooldown_ms").and_then(Value::as_u64) {
                    stage.cooldown_ms = cd;
                }
                if let Some(en) = obj.get("enabled").and_then(Value::as_bool) {
                    stage.enabled = en;
                }
                if let Some(form) = obj.get("formation_name").and_then(Value::as_str) {
                    stage.formation_name = Some(form.to_owned());
                }
                if let Some(sw) = obj.get("stop_on_win").and_then(Value::as_bool) {
                    stage.stop_on_win = sw;
                    if sw {
                        stage.stop_condition = QueueStopCondition::OnWin;
                    }
                }
                if let Some(sc) = obj
                    .get("stop_condition")
                    .and_then(Value::as_str)
                    .and_then(parse_stop_condition)
                {
                    stage.stop_condition = sc;
                }
                if let Some(ce) = obj.get("condition_expr").and_then(Value::as_str) {
                    stage.condition_expr = ce.to_owned();
                }
                if let Some(ext) = obj.get("recorded_ext").and_then(Value::as_str) {
                    stage.recorded_ext = Some(ext.to_owned());
                }
                if let Some(cmd) = obj.get("recorded_cmd").and_then(Value::as_str) {
                    stage.recorded_cmd = Some(cmd.to_owned());
                }
                if let Some(p) = obj
                    .get("recorded_params")
                    .or_else(|| obj.get("recorded_params_json"))
                {
                    if let Some(s) = p.as_str() {
                        stage.recorded_params =
                            serde_json::from_str::<Value>(s).ok().or_else(|| Some(p.clone()));
                    } else if !p.is_null() {
                        stage.recorded_params = Some(p.clone());
                    }
                }
                if let Some(ext) = obj.get("reset_ext").and_then(Value::as_str) {
                    stage.reset_ext = Some(ext.to_owned());
                }
                if let Some(cmd) = obj.get("reset_cmd").and_then(Value::as_str) {
                    stage.reset_cmd = Some(cmd.to_owned());
                }
                if let Some(p) = obj
                    .get("reset_params")
                    .or_else(|| obj.get("reset_params_json"))
                {
                    if let Some(s) = p.as_str() {
                        stage.reset_params =
                            serde_json::from_str::<Value>(s).ok().or_else(|| Some(p.clone()));
                    } else if !p.is_null() {
                        stage.reset_params = Some(p.clone());
                    }
                }
                stages.push(stage);
            }
        }
        settings.queue.stages = stages;
        changed = true;
    }

    if let Some(v) = map.get("headless").and_then(Value::as_bool) {
        settings.queue.headless = v;
        changed = true;
    }
    if let Some(v) = map.get("notify").and_then(Value::as_bool) {
        settings.queue.notify = v;
        changed = true;
    }
    if let Some(v) = map.get("speak").and_then(Value::as_bool) {
        settings.queue.speak = v;
        changed = true;
    }
    if let Some(v) = map.get("warned").and_then(Value::as_bool) {
        settings.queue.warned = v;
        changed = true;
    }
    if let Some(v) = map.get("auto_ride_charge").and_then(Value::as_bool) {
        settings.queue.auto_ride_charge = v;
        changed = true;
    }
    if let Some(v) = map.get("hospital_heal").and_then(Value::as_bool) {
        settings.queue.hospital_heal = v;
        changed = true;
    }
    if let Some(v) = map.get("suicide_interval_ms").and_then(Value::as_u64) {
        settings.queue.suicide_interval_ms = v;
        changed = true;
    }
    if let Some(v) = map.get("suicide_pet_id").and_then(Value::as_u64) {
        settings.queue.suicide_pet_id = v as u32;
        changed = true;
    }

    changed
}

fn import_strategy_group(settings: &mut AppSettings, root: &Map<String, Value>) -> bool {
    let mut changed = false;

    if let Some(v) = root
        .get("auto_save_matched_replays")
        .and_then(Value::as_bool)
    {
        settings.strategy.auto_save_matched_replays = v;
        changed = true;
    }

    if let Some(map) = root.get("strategy").and_then(Value::as_object) {
        if let Some(v) = map.get("last_type") {
            if v.is_null() {
                settings.strategy.last_type = None;
                changed = true;
            } else if let Some(s) = v.as_str() {
                settings.strategy.last_type = Some(s.to_owned());
                changed = true;
            }
        }
        if let Some(v) = map.get("last_name").and_then(Value::as_str) {
            settings.strategy.last_name = v.to_owned();
            changed = true;
        }
        if let Some(v) = map.get("sort").and_then(Value::as_i64) {
            settings.strategy.sort = v as i32;
            changed = true;
        }
        if let Some(arr) = map.get("exclusions").and_then(Value::as_array) {
            settings.strategy.exclusions = arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            changed = true;
        }
        if let Some(v) = map
            .get("auto_save_matched_replays")
            .and_then(Value::as_bool)
        {
            settings.strategy.auto_save_matched_replays = v;
            changed = true;
        }
    }

    changed
}

fn parse_battle_mode(v: &Value) -> Option<BattleMode> {
    if let Some(n) = v.as_u64() {
        return Some(BattleMode::from_u8(n as u8));
    }
    match v.as_str()?.trim().to_ascii_lowercase().as_str() {
        "0" | "full" => Some(BattleMode::Full),
        "1" | "simplified" | "simple" => Some(BattleMode::Simplified),
        "2" | "ultra_fast" | "ultrafast" | "fast" | "skip" => Some(BattleMode::UltraFast),
        _ => None,
    }
}

fn parse_preset(v: &Value) -> Option<PerformancePreset> {
    match v.as_str()?.trim().to_ascii_lowercase().as_str() {
        "potato" | "low" => Some(PerformancePreset::Potato),
        "balanced" | "medium" => Some(PerformancePreset::Balanced),
        "high_quality" | "high" => Some(PerformancePreset::HighQuality),
        "headless_grind" | "headless" => Some(PerformancePreset::HeadlessGrind),
        _ => None,
    }
}

fn parse_graphics_backend(v: &Value) -> Option<GraphicsBackendPref> {
    match v.as_str()?.trim().to_ascii_lowercase().as_str() {
        "auto" => Some(GraphicsBackendPref::Auto),
        "dx12" | "d3d12" => Some(GraphicsBackendPref::Dx12),
        "vulkan" | "vk" => Some(GraphicsBackendPref::Vulkan),
        "opengl" | "gl" => Some(GraphicsBackendPref::OpenGl),
        "software" | "sw" | "cpu" => Some(GraphicsBackendPref::Software),
        _ => None,
    }
}

fn parse_stage_quality(v: &Value) -> Option<StageQualityPref> {
    if let Some(n) = v.as_u64() {
        return match n {
            0 => Some(StageQualityPref::Low),
            1 => Some(StageQualityPref::Medium),
            2 => Some(StageQualityPref::High),
            _ => Some(StageQualityPref::Best),
        };
    }
    match v.as_str()?.trim().to_ascii_lowercase().as_str() {
        "low" => Some(StageQualityPref::Low),
        "medium" | "med" => Some(StageQualityPref::Medium),
        "high" => Some(StageQualityPref::High),
        "best" | "ultra" => Some(StageQualityPref::Best),
        _ => None,
    }
}

fn parse_theme(v: &Value) -> Option<ThemeKind> {
    match v.as_str()?.trim().to_ascii_lowercase().as_str() {
        "obsidian_dark" | "obsidian" | "dark" => Some(ThemeKind::ObsidianDark),
        "daylight_silk" | "daylight" | "light" => Some(ThemeKind::DaylightSilk),
        "midnight_neon" | "neon" | "midnight" => Some(ThemeKind::MidnightNeon),
        _ => None,
    }
}

fn parse_panel_tab(v: &Value) -> Option<PanelTab> {
    match v.as_str()?.trim().to_ascii_lowercase().as_str() {
        "dashboard" | "home" | "engine" => Some(PanelTab::Dashboard),
        "daily" => Some(PanelTab::Daily),
        "queue" | "grind" => Some(PanelTab::Queue),
        "battle" | "strategy" => Some(PanelTab::Battle),
        "accounts" | "account" => Some(PanelTab::Accounts),
        "diagnostics" | "diag" | "logs" => Some(PanelTab::Diagnostics),
        _ => None,
    }
}

fn parse_grind_action(s: &str) -> Option<GrindAction> {
    match s.trim().to_ascii_lowercase().as_str() {
        "prepare" => Some(GrindAction::Prepare),
        "run" => Some(GrindAction::Run),
        "reset" => Some(GrindAction::Reset),
        "return" => Some(GrindAction::Return),
        "suicide" => Some(GrindAction::Suicide),
        "preset" => Some(GrindAction::Preset),
        _ => None,
    }
}

fn parse_stop_condition(s: &str) -> Option<QueueStopCondition> {
    match s.trim().to_ascii_lowercase().as_str() {
        "repeat_count" | "repeat" | "count" => Some(QueueStopCondition::RepeatCount),
        "unlimited" | "infinite" | "loop" => Some(QueueStopCondition::Unlimited),
        "on_win" | "win" => Some(QueueStopCondition::OnWin),
        "alive_expr" | "alive" => Some(QueueStopCondition::AliveExpr),
        "trait_expr" | "trait" => Some(QueueStopCondition::TraitExpr),
        "on_drop_item" | "drop" | "item" => Some(QueueStopCondition::OnDropItem),
        _ => None,
    }
}

fn parse_model_rules(val: &Value) -> Option<Vec<ModelTransmogRule>> {
    if let Some(arr) = val.as_array() {
        let mut out = Vec::new();
        for item in arr {
            if let Ok(rule) = serde_json::from_value::<ModelTransmogRule>(item.clone()) {
                out.push(rule);
            } else if let Some(obj) = item.as_object() {
                let source_id = obj
                    .get("source_id")
                    .or_else(|| obj.get("from_id"))
                    .or_else(|| obj.get("source"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32;
                let target_id = obj
                    .get("target_id")
                    .or_else(|| obj.get("to_id"))
                    .or_else(|| obj.get("target"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32;
                if source_id > 0 && target_id > 0 {
                    out.push(ModelTransmogRule {
                        source_id,
                        target_id,
                    });
                }
            }
        }
        return Some(out);
    }
    if let Some(map) = val.as_object() {
        let mut out = Vec::new();
        for (k, v) in map {
            if let (Ok(source_id), Some(target_id)) = (k.trim().parse::<u32>(), v.as_u64()) {
                if source_id > 0 && target_id > 0 {
                    out.push(ModelTransmogRule {
                        source_id,
                        target_id: target_id as u32,
                    });
                }
            }
        }
        return Some(out);
    }
    None
}

fn parse_scale_percent(v: &Value) -> Option<u32> {
    if let Some(u) = v.as_u64() {
        if u <= 5 {
            return Some((u * 100) as u32);
        }
        return Some(u.min(u32::MAX as u64) as u32);
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f > 0.0 {
            if f <= 5.0 {
                return Some((f * 100.0).round() as u32);
            }
            return Some(f.round() as u32);
        }
    }
    None
}
