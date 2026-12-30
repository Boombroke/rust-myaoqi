//! Compatibility parser for legacy `config.ini` files from Aoqi Rust Launcher v1.

use std::path::Path;

use aoqi_protocol::EngineBackendKind;

use crate::settings::AppSettings;

/// Apply settings from a legacy `config.ini` document onto `settings`.
///
/// Unparseable lines or out-of-range numeric values are recorded in
/// `settings.warnings` without aborting migration. Plaintext `cookie` entries
/// are never persisted into `settings.toml`.
pub fn import_legacy_ini(settings: &mut AppSettings, text: &str) {
    let mut section = String::new();
    let mut warnings = Vec::new();
    let mut raw_kind: Option<String> = None;
    let mut raw_path: Option<String> = None;

    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim().trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            warnings.push(format!("config.ini:{} 无法解析，已忽略", idx + 1));
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        let bad = |warnings: &mut Vec<String>, what: &str| {
            warnings.push(format!("config.ini:{} {} 无效: {}", idx + 1, what, value));
        };

        match (section.as_str(), key.as_str()) {
            ("engine", "engine_kind") | ("engine", "kind") => {
                raw_kind = Some(value.to_ascii_lowercase());
            }
            ("engine", "path") => {
                if !value.is_empty() {
                    raw_path = Some(value.to_owned());
                }
            }
            ("engine", "url") => {
                if !value.is_empty() {
                    if value.to_ascii_lowercase().contains(".swf") {
                        settings.engine.swf_url = value.to_owned();
                    } else if value.starts_with("http://") || value.starts_with("https://") {
                        settings.engine.h5_url = value.to_owned();
                    } else {
                        settings.engine.swf_url = value.to_owned();
                    }
                }
            }
            ("engine", "base") => {
                if !value.is_empty() {
                    settings.engine.base_url = value.to_owned();
                }
            }
            ("engine", "referer") => {
                if !value.is_empty() {
                    settings.engine.referer = value.to_owned();
                }
            }
            ("engine", "width") => match value.parse::<u32>() {
                Ok(v) => settings.engine.width = v,
                Err(_) => bad(&mut warnings, "width"),
            },
            ("engine", "height") => match value.parse::<u32>() {
                Ok(v) => settings.engine.height = v,
                Err(_) => bad(&mut warnings, "height"),
            },
            ("engine", "frame_rate") => match value.parse::<u32>() {
                Ok(v) => settings.performance.target_fps = v,
                Err(_) => bad(&mut warnings, "frame_rate"),
            },
            ("engine", "cookie") => {
                if !value.is_empty() {
                    warnings.push(
                        "config.ini 中的明文 cookie 字段已出于安全考虑忽略，请使用内置安全登录会话"
                            .to_owned(),
                    );
                }
            }
            ("engine", "extra_args") => {
                settings.engine.extra_args = value.to_owned();
            }
            ("engine", "ruffle_no_gui") => {
                if parse_bool(value).is_none() {
                    bad(&mut warnings, "ruffle_no_gui");
                }
            }
            ("engine", "no_auto_login") => {
                if parse_bool(value).is_none() {
                    bad(&mut warnings, "no_auto_login");
                }
            }
            ("engine", "h5_js_heap_mb") => {
                let mut v = settings.engine.h5_js_heap_mb as u64;
                parse_u64(value, 256, 8192, &mut v, &mut warnings, "h5_js_heap_mb");
                settings.engine.h5_js_heap_mb = v as u32;
            }
            ("engine", "h5_debug_port") => {
                let mut v = settings.engine.h5_debug_port as u64;
                parse_u64(value, 1024, 65_535, &mut v, &mut warnings, "h5_debug_port");
                settings.engine.h5_debug_port = v as u16;
            }
            ("memory", "poll_ms") => {
                parse_u64(
                    value,
                    250,
                    60_000,
                    &mut settings.memory.poll_ms,
                    &mut warnings,
                    "poll_ms",
                );
            }
            ("memory", "soft_limit_mb") => {
                parse_u64(
                    value,
                    128,
                    1_048_576,
                    &mut settings.memory.soft_limit_mb,
                    &mut warnings,
                    "soft_limit_mb",
                );
            }
            ("memory", "hard_limit_mb") => {
                parse_u64(
                    value,
                    256,
                    1_048_576,
                    &mut settings.memory.hard_limit_mb,
                    &mut warnings,
                    "hard_limit_mb",
                );
            }
            ("memory", "job_headroom_mb") => {
                parse_u64(
                    value,
                    64,
                    65_536,
                    &mut settings.memory.job_headroom_mb,
                    &mut warnings,
                    "job_headroom_mb",
                );
            }
            ("memory", "sustain_samples") => {
                let mut v = settings.memory.sustain_samples as u64;
                parse_u64(value, 1, 60, &mut v, &mut warnings, "sustain_samples");
                settings.memory.sustain_samples = v as u32;
            }
            ("memory", "grace_ms") => {
                parse_u64(
                    value,
                    0,
                    3_600_000,
                    &mut settings.memory.grace_ms,
                    &mut warnings,
                    "grace_ms",
                );
            }
            ("memory", "trim_interval_ms") => {
                parse_u64(
                    value,
                    1_000,
                    3_600_000,
                    &mut settings.memory.trim_interval_ms,
                    &mut warnings,
                    "trim_interval_ms",
                );
            }
            ("memory", "trim_on_soft") => match parse_bool(value) {
                Some(v) => settings.memory.trim_on_soft = v,
                None => bad(&mut warnings, "trim_on_soft"),
            },
            ("memory", "auto_restart") => match parse_bool(value) {
                Some(v) => settings.memory.auto_restart = v,
                None => bad(&mut warnings, "auto_restart"),
            },
            ("memory", "restart_cooldown_ms") => {
                parse_u64(
                    value,
                    0,
                    600_000,
                    &mut settings.memory.restart_cooldown_ms,
                    &mut warnings,
                    "restart_cooldown_ms",
                );
            }
            ("memory", "max_restarts") => {
                let mut v = settings.memory.max_restarts as u64;
                parse_u64(value, 0, 1_000, &mut v, &mut warnings, "max_restarts");
                settings.memory.max_restarts = v as u32;
            }
            ("memory", "restart_window_ms") => {
                parse_u64(
                    value,
                    1_000,
                    86_400_000,
                    &mut settings.memory.restart_window_ms,
                    &mut warnings,
                    "restart_window_ms",
                );
            }
            ("memory", "enable_job_limit") => match parse_bool(value) {
                Some(v) => settings.memory.enable_job_limit = v,
                None => bad(&mut warnings, "enable_job_limit"),
            },
            ("ui", "log_max_mb") => {
                parse_u64(
                    value,
                    1,
                    512,
                    &mut settings.log_max_mb,
                    &mut warnings,
                    "log_max_mb",
                );
            }
            ("ui", "memory_csv") => match parse_bool(value) {
                Some(v) => settings.memory_csv = v,
                None => bad(&mut warnings, "memory_csv"),
            },
            _ => {}
        }
    }

    // Resolve backend kind and optional browser path together so INI key order
    // never affects detection.
    if let Some(kind) = raw_kind.as_deref() {
        settings.engine.backend = match kind {
            "h5" | "h5_edge" | "h5_edgewebview" | "edge" | "web" | "h5_fallback" => {
                EngineBackendKind::H5Fallback
            }
            "mock" => EngineBackendKind::Mock,
            "ruffle" | "upstream" | "aoqi" | "fork" | "aoqi_fork" | "mypura" | "rustflash"
            | "rust_flash" => EngineBackendKind::RustFlash,
            _ => infer_backend_from_path(raw_path.as_deref()),
        };
    } else if raw_path.is_some() {
        let inferred = infer_backend_from_path(raw_path.as_deref());
        if inferred != EngineBackendKind::RustFlash {
            settings.engine.backend = inferred;
        }
    }

    if let Some(path) = raw_path {
        if settings.engine.backend == EngineBackendKind::H5Fallback || looks_like_browser_path(&path)
        {
            settings.engine.browser_path = path;
        }
    }

    settings.warnings.extend(warnings);
    settings.normalize();
}

fn looks_like_browser_path(path: &str) -> bool {
    let name = Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        name.as_str(),
        "chrome.exe" | "msedge.exe" | "chromium.exe" | "brave.exe" | "chrome" | "msedge"
    )
}

fn infer_backend_from_path(path: Option<&str>) -> EngineBackendKind {
    let Some(path) = path else {
        return EngineBackendKind::RustFlash;
    };
    let name = Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if looks_like_browser_path(path) {
        EngineBackendKind::H5Fallback
    } else if name.contains("mock") {
        EngineBackendKind::Mock
    } else {
        EngineBackendKind::RustFlash
    }
}

fn parse_u64(
    value: &str,
    min: u64,
    max: u64,
    target: &mut u64,
    warnings: &mut Vec<String>,
    name: &str,
) {
    match value.parse::<u64>() {
        Ok(v) if (min..=max).contains(&v) => *target = v,
        _ => warnings.push(format!("{name} 超出允许范围 {min}..={max}，保留原值: {value}")),
    }
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}
