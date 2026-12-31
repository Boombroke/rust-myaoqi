mod profile;
mod ranked;
mod bag;
mod companion;
mod battle_card;
mod feedback;
mod elite;
mod ride;
mod lineup;
mod external_page;
pub mod actions;
pub mod app;
pub mod capture;
pub mod input;

use std::path::PathBuf;

use aoqi_protocol::{PanelTab, PerformancePreset, ThemeKind};

/// Parsed CLI options handed from `aoqi-client.rs` to the runtime coordinator.
#[derive(Debug, Clone)]
pub struct ClientLaunchArgs {
    pub root: Option<PathBuf>,
    pub account: Option<String>,
    pub preset: Option<String>,
    pub swf_url: Option<String>,
    pub ipc_port: Option<u16>,
    pub ipc_token: Option<String>,
    pub smoke_screenshot: Option<PathBuf>,
    pub smoke_seconds: u64,
    pub smoke_tab: Option<String>,
    pub smoke_theme: Option<String>,
    pub smoke_headless: bool,
    pub smoke_replay: Option<PathBuf>,
    pub smoke_clicks: Vec<String>,
    pub smoke_xts: Vec<String>,
    pub smoke_snaps: Vec<String>,
    pub smoke_sidebars: Vec<f64>,
    pub smoke_size: Option<String>,
    pub smoke_fullscreen: bool,
    pub gpu_power: Option<String>,
    pub backend: Option<String>,
    pub resolution: Option<String>,
    pub fps: Option<String>,
}

/// Scheduled stage click in logical `960x560` Flash stage coordinates for E2E smoke QA.
#[derive(Debug, Clone)]
pub struct SmokeClick {
    pub stage_x: f64,
    pub stage_y: f64,
    pub at_secs: f64,
    pub fired: bool,
}

/// Scheduled read-only Xt command for live E2E verification (`EXT/CMD@SECS`).
#[derive(Debug, Clone)]
pub struct SmokeXt {
    pub ext: String,
    pub cmd: String,
    pub at_secs: f64,
    pub fired: bool,
}

/// Scheduled intermediate QA snapshot (`PATH@SECS`) without exiting.
#[derive(Debug, Clone)]
pub struct SmokeSnap {
    pub path: PathBuf,
    pub at_secs: f64,
    pub fired: bool,
}

/// Scheduled sidebar toggle timestamp for testing live Control Center / automation overlay impact.
#[derive(Debug, Clone)]
pub struct SmokeSidebarToggle {
    pub at_secs: f64,
    pub fired: bool,
}

/// Visual QA smoke-capture parameters when `--smoke-screenshot` is active.
#[derive(Debug, Clone)]
pub struct SmokeConfig {
    pub screenshot_path: PathBuf,
    pub duration_secs: u64,
    pub clicks: Vec<SmokeClick>,
    pub xts: Vec<SmokeXt>,
    pub snaps: Vec<SmokeSnap>,
    pub sidebars: Vec<SmokeSidebarToggle>,
}

pub fn parse_smoke_snap(raw: &str) -> Option<SmokeSnap> {
    let (path_str, secs_str) = raw.trim().rsplit_once('@')?;
    let path_str = path_str.trim();
    let at_secs: f64 = secs_str.trim().parse().ok()?;
    if path_str.is_empty() || !at_secs.is_finite() || at_secs < 0.0 {
        return None;
    }
    Some(SmokeSnap {
        path: PathBuf::from(path_str),
        at_secs,
        fired: false,
    })
}

pub fn parse_smoke_size(raw: &str) -> Option<(u32, u32)> {
    let lower = raw.trim().to_ascii_lowercase();
    let (w_s, h_s) = lower.split_once('x')?;
    let w: u32 = w_s.trim().parse().ok()?;
    let h: u32 = h_s.trim().parse().ok()?;
    if !(320..=7680).contains(&w) || !(240..=4320).contains(&h) {
        return None;
    }
    Some((w, h))
}

pub fn parse_smoke_xt(raw: &str) -> Option<SmokeXt> {
    let (target, secs_str) = raw.trim().split_once('@')?;
    let (ext, cmd) = target.split_once('/')?;
    let ext = ext.trim();
    let cmd = cmd.trim();
    let at_secs: f64 = secs_str.trim().parse().ok()?;
    if ext.is_empty() || cmd.is_empty() || !at_secs.is_finite() || at_secs < 0.0 {
        return None;
    }
    Some(SmokeXt {
        ext: ext.to_owned(),
        cmd: cmd.to_owned(),
        at_secs,
        fired: false,
    })
}

pub fn parse_smoke_click(raw: &str) -> Option<SmokeClick> {
    let (coords, secs_str) = raw.trim().split_once('@')?;
    let (x_str, y_str) = coords.split_once(',')?;
    let stage_x: f64 = x_str.trim().parse().ok()?;
    let stage_y: f64 = y_str.trim().parse().ok()?;
    let at_secs: f64 = secs_str.trim().parse().ok()?;
    if !stage_x.is_finite() || !stage_y.is_finite() || !at_secs.is_finite() || at_secs < 0.0 {
        return None;
    }
    Some(SmokeClick {
        stage_x: stage_x.clamp(0.0, 960.0),
        stage_y: stage_y.clamp(0.0, 560.0),
        at_secs,
        fired: false,
    })
}

pub fn parse_preset(raw: &str) -> Option<PerformancePreset> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "potato" | "low" | "eco" => Some(PerformancePreset::Potato),
        "balanced" | "normal" | "mid" => Some(PerformancePreset::Balanced),
        "high" | "high_quality" | "hq" => Some(PerformancePreset::HighQuality),
        "headless" | "headless_grind" | "zen" | "0fps" => Some(PerformancePreset::HeadlessGrind),
        _ => None,
    }
}

pub fn parse_tab(raw: &str) -> Option<PanelTab> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "dashboard" | "perf" | "engine" => Some(PanelTab::Dashboard),
        "settings" | "basic" | "accounts" | "account" | "appearance" | "theme" => {
            Some(PanelTab::Accounts)
        }
        "resources" | "resource" | "res" => Some(PanelTab::Resources),
        "daily" => Some(PanelTab::Daily),
        "queue" | "grind" => Some(PanelTab::Queue),
        "activity" | "act" | "event" => Some(PanelTab::Activity),
        "lineup" | "battle" | "replay" | "strategy" => Some(PanelTab::Battle),
        "story" | "task" => Some(PanelTab::Story),
        "other" | "others" | "misc" => Some(PanelTab::Other),
        "diagnostics" | "diag" | "logs" | "packets" => Some(PanelTab::Diagnostics),
        _ => None,
    }
}

pub fn parse_theme(raw: &str) -> Option<ThemeKind> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "dark" | "obsidian" | "obsidian_dark" => Some(ThemeKind::ObsidianDark),
        "light" | "daylight" | "daylight_silk" => Some(ThemeKind::DaylightSilk),
        "neon" | "midnight" | "midnight_neon" => Some(ThemeKind::MidnightNeon),
        _ => None,
    }
}

pub fn run(args: ClientLaunchArgs) -> anyhow::Result<()> {
    app::run_client(args)
}
