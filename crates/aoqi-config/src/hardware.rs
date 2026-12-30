//! Host hardware detection and automatic performance preset selection.

use aoqi_protocol::PerformancePreset;
use serde::{Deserialize, Serialize};

/// Snapshot of host RAM and CPU concurrency used to pick an optimal
/// [`PerformancePreset`] on first startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareProfile {
    pub total_ram_mb: u64,
    pub logical_cores: u32,
    pub recommended_preset: PerformancePreset,
}

impl HardwareProfile {
    /// Detect the current machine's physical RAM and logical core count.
    pub fn detect() -> Self {
        let total_ram_mb = detect_total_ram_mb().unwrap_or(8_192);
        let logical_cores = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(4);
        Self::from_specs(total_ram_mb, logical_cores)
    }

    /// Construct a [`HardwareProfile`] from explicit hardware metrics and
    /// compute its recommended preset.
    pub fn from_specs(total_ram_mb: u64, logical_cores: u32) -> Self {
        let recommended_preset = Self::recommend_preset(total_ram_mb, logical_cores);
        Self {
            total_ram_mb,
            logical_cores,
            recommended_preset,
        }
    }

    /// Recommend a [`PerformancePreset`] from total RAM (MiB) and logical cores:
    /// - [`PerformancePreset::Potato`] if `total_ram_mb <= 8192` or `logical_cores <= 4`
    /// - [`PerformancePreset::Balanced`] if `total_ram_mb <= 16384`
    /// - [`PerformancePreset::HighQuality`] otherwise
    pub fn recommend_preset(total_ram_mb: u64, logical_cores: u32) -> PerformancePreset {
        if total_ram_mb <= 8_192 || logical_cores <= 4 {
            PerformancePreset::Potato
        } else if total_ram_mb <= 16_384 {
            PerformancePreset::Balanced
        } else {
            PerformancePreset::HighQuality
        }
    }

    /// Human-readable Chinese summary suitable for UI banners and logs.
    pub fn summary_zh(&self) -> String {
        let ram_gb = self.total_ram_mb as f64 / 1024.0;
        format!(
            "{ram_gb:.1} GB 内存 ({} MB) · {} 逻辑核心 · 推荐预设：{}",
            self.total_ram_mb,
            self.logical_cores,
            self.recommended_preset.label_zh()
        )
    }
}

#[cfg(windows)]
fn detect_total_ram_mb() -> Option<u64> {
    use std::mem::{size_of, zeroed};

    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    }

    // SAFETY: `MemoryStatusEx` matches the Win32 `MEMORYSTATUSEX` ABI layout,
    // `dw_length` is initialized to its exact byte size, and the pointer is
    // valid for writes for the duration of the call.
    let mut status: MemoryStatusEx = unsafe { zeroed() };
    status.dw_length = size_of::<MemoryStatusEx>() as u32;
    let ok = unsafe { GlobalMemoryStatusEx(&mut status as *mut MemoryStatusEx) };
    if ok != 0 && status.ull_total_phys > 0 {
        Some(status.ull_total_phys / (1024 * 1024))
    } else {
        None
    }
}

#[cfg(not(windows))]
fn detect_total_ram_mb() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kb = rest.split_whitespace().next()?.parse::<u64>().ok()?;
            return Some(kb / 1024);
        }
    }
    None
}
