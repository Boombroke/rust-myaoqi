//! System Chromium-based browser discovery (Microsoft Edge and Google Chrome).

use std::path::{Path, PathBuf};

/// Detects a Chromium-based system browser suitable for ephemeral official login.
///
/// Resolution order:
/// 1. `preferred` path (when `Some`, non-empty, and points to an existing file).
/// 2. Microsoft Edge in `Program Files (x86)` then `Program Files`.
/// 3. Google Chrome in `Program Files` then `Program Files (x86)`.
/// 4. Per-user Edge/Chrome installs under `LOCALAPPDATA`.
pub fn detect_system_browser(preferred: Option<&str>) -> Option<PathBuf> {
    if let Some(raw) = preferred {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let path = PathBuf::from(trimmed);
            if path.is_file() {
                return Some(path);
            }
        }
    }

    for candidate in standard_browser_candidates() {
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}

/// Returns a concise human-readable browser display name for UI status reporting.
pub(crate) fn browser_display_name(path: &Path) -> String {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Browser")
        .to_ascii_lowercase();
    match stem.as_str() {
        "msedge" => "Microsoft Edge".to_owned(),
        "chrome" => "Google Chrome".to_owned(),
        _ => path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("Browser")
            .to_owned(),
    }
}

fn standard_browser_candidates() -> Vec<PathBuf> {
    let pf_x86 = std::env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
    let pf = std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));

    let mut candidates = vec![
        pf_x86.join(r"Microsoft\Edge\Application\msedge.exe"),
        pf.join(r"Microsoft\Edge\Application\msedge.exe"),
        pf.join(r"Google\Chrome\Application\chrome.exe"),
        pf_x86.join(r"Google\Chrome\Application\chrome.exe"),
    ];

    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        candidates.push(local_app_data.join(r"Microsoft\Edge\Application\msedge.exe"));
        candidates.push(local_app_data.join(r"Google\Chrome\Application\chrome.exe"));
    }

    // Deduplicate while preserving search order.
    let mut unique = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        if !unique.iter().any(|existing: &PathBuf| {
            existing
                .to_string_lossy()
                .eq_ignore_ascii_case(&candidate.to_string_lossy())
        }) {
            unique.push(candidate);
        }
    }
    unique
}
