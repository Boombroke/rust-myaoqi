//! Host hardware detection (RAM, CPU cores, Intel/AMD/NVIDIA GPU vendor & tier,
//! and primary display resolution/refresh rate) and automatic performance tuning.

use aoqi_protocol::{
    DisplaySpec, FrameRateTarget, GpuClass, GpuInfoSummary, GpuTier, GpuVendor, PerformancePreset,
    ResolutionTarget, StageQualityPref,
};
use serde::{Deserialize, Serialize};

/// Snapshot of host RAM, CPU concurrency, GPU vendor/tier, and monitor capabilities
/// used to pick an optimal preset, resolution (720P–4K), and frame rate (30–120 FPS).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareProfile {
    pub total_ram_mb: u64,
    pub logical_cores: u32,
    pub recommended_preset: PerformancePreset,
    #[serde(default)]
    pub gpu: Option<GpuInfoSummary>,
    #[serde(default)]
    pub display: DisplaySpec,
    #[serde(default)]
    pub recommended_resolution: ResolutionTarget,
    #[serde(default)]
    pub recommended_fps: FrameRateTarget,
    #[serde(default)]
    pub recommended_quality: StageQualityPref,
    #[serde(default)]
    pub recommended_frame_interp: i32,
}

impl HardwareProfile {
    /// Detect the current machine's physical RAM, logical core count, and primary monitor.
    ///
    /// Live GPU classification is enriched once `wgpu` selects the active adapter via
    /// [`Self::with_gpu_and_display`].
    pub fn detect() -> Self {
        let total_ram_mb = detect_total_ram_mb().unwrap_or(8_192);
        let logical_cores = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(4);
        let display = detect_primary_display();
        let mut profile = Self::from_specs(total_ram_mb, logical_cores);
        profile.display = display;
        let (preset, res, fps, qual, interp) =
            Self::recommend_without_gpu(total_ram_mb, logical_cores, display);
        profile.recommended_preset = preset;
        profile.recommended_resolution = res;
        profile.recommended_fps = fps;
        profile.recommended_quality = qual;
        profile.recommended_frame_interp = interp;
        profile
    }

    /// Construct a [`HardwareProfile`] from explicit RAM/CPU metrics (legacy/unit-test entry).
    pub fn from_specs(total_ram_mb: u64, logical_cores: u32) -> Self {
        let display = DisplaySpec::default();
        let (recommended_preset, recommended_resolution, recommended_fps, recommended_quality, recommended_frame_interp) =
            Self::recommend_without_gpu(total_ram_mb, logical_cores, display);
        Self {
            total_ram_mb,
            logical_cores,
            recommended_preset,
            gpu: None,
            display,
            recommended_resolution,
            recommended_fps,
            recommended_quality,
            recommended_frame_interp,
        }
    }

    /// Enrich (or construct) a [`HardwareProfile`] with a live detected GPU and monitor spec.
    pub fn with_gpu_and_display(
        total_ram_mb: u64,
        logical_cores: u32,
        gpu: GpuInfoSummary,
        display: DisplaySpec,
    ) -> Self {
        let (preset, res, fps, qual, interp) =
            Self::recommend_profile(total_ram_mb, logical_cores, &gpu, display);
        Self {
            total_ram_mb,
            logical_cores,
            recommended_preset: preset,
            gpu: Some(gpu),
            display,
            recommended_resolution: res,
            recommended_fps: fps,
            recommended_quality: qual,
            recommended_frame_interp: interp,
        }
    }

    /// Update this profile in-place once the live GPU adapter & monitor are known.
    pub fn apply_live_gpu_and_display(&mut self, gpu: GpuInfoSummary, display: DisplaySpec) {
        let updated =
            Self::with_gpu_and_display(self.total_ram_mb, self.logical_cores, gpu, display);
        *self = updated;
    }

    /// Recommend a [`PerformancePreset`] from total RAM (MiB) and logical cores alone:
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

    fn recommend_without_gpu(
        total_ram_mb: u64,
        logical_cores: u32,
        display: DisplaySpec,
    ) -> (
        PerformancePreset,
        ResolutionTarget,
        FrameRateTarget,
        StageQualityPref,
        i32,
    ) {
        let preset = Self::recommend_preset(total_ram_mb, logical_cores);
        let mon_res = display.native_resolution_tier();
        let mon_fps = display.native_fps_tier();
        match preset {
            PerformancePreset::Potato => (
                preset,
                ResolutionTarget::P720,
                if total_ram_mb <= 4_096 || logical_cores <= 2 {
                    FrameRateTarget::Fps30
                } else {
                    mon_fps.min(FrameRateTarget::Fps60)
                },
                StageQualityPref::Low,
                0,
            ),
            PerformancePreset::Balanced => (
                preset,
                mon_res.min(ResolutionTarget::P1080),
                mon_fps.min(FrameRateTarget::Fps60),
                StageQualityPref::Medium,
                0,
            ),
            PerformancePreset::HighQuality => (
                preset,
                mon_res.min(ResolutionTarget::P1440),
                mon_fps.min(FrameRateTarget::Fps90),
                StageQualityPref::High,
                if mon_fps >= FrameRateTarget::Fps90 { 1 } else { 0 },
            ),
            PerformancePreset::HeadlessGrind => (
                preset,
                ResolutionTarget::P720,
                FrameRateTarget::Fps30,
                StageQualityPref::Low,
                0,
            ),
        }
    }

    /// Computes the optimal `(preset, resolution, fps_target, quality, frame_interp)`
    /// balancing **high-spec fidelity & high-refresh smoothness** with **low-spec
    /// Intel/AMD iGPU zero-stutter fluidity**.
    pub fn recommend_profile(
        total_ram_mb: u64,
        logical_cores: u32,
        gpu: &GpuInfoSummary,
        display: DisplaySpec,
    ) -> (
        PerformancePreset,
        ResolutionTarget,
        FrameRateTarget,
        StageQualityPref,
        i32,
    ) {
        let mon_res = display.native_resolution_tier();
        let mon_fps = display.native_fps_tier();
        let very_low_cpu_ram = total_ram_mb <= 4_096 || logical_cores <= 2;
        let low_cpu_ram = total_ram_mb <= 8_192 || logical_cores <= 4;

        if very_low_cpu_ram || gpu.tier == GpuTier::Software {
            return (
                PerformancePreset::Potato,
                ResolutionTarget::P720,
                FrameRateTarget::Fps30,
                StageQualityPref::Low,
                0,
            );
        }

        match gpu.tier {
            GpuTier::Software => (
                PerformancePreset::Potato,
                ResolutionTarget::P720,
                FrameRateTarget::Fps30,
                StageQualityPref::Low,
                0,
            ),
            GpuTier::EntryIgpu => {
                // Legacy Intel HD/UHD 600-630, N100 UHD, AMD Vega 3 / R5:
                // 720P + CAS looks crisp on laptops and guarantees zero stutter.
                let fps = if low_cpu_ram {
                    FrameRateTarget::Fps30
                } else {
                    mon_fps.min(FrameRateTarget::Fps60)
                };
                (
                    PerformancePreset::Potato,
                    ResolutionTarget::P720,
                    fps,
                    StageQualityPref::Low,
                    0,
                )
            }
            GpuTier::MainstreamIgpu => {
                // Intel UHD 730-770 / Iris Xe, AMD Radeon 610M / 660M / Vega 6-8:
                // On 8 GB / 4-core laptops, use Potato 720P@60; on 16 GB+ machines,
                // Balanced 1080P@60 runs silky smooth with unified-RAM discipline.
                if low_cpu_ram {
                    (
                        PerformancePreset::Potato,
                        ResolutionTarget::P720,
                        mon_fps.min(FrameRateTarget::Fps60),
                        StageQualityPref::Low,
                        0,
                    )
                } else {
                    let lower_name = gpu.name.to_ascii_lowercase();
                    // 2-CU AMD 610M shines with Low (0x MSAA) + CAS at 1080P60;
                    // Iris Xe / 660M / Vega 8 comfortably handle 2x MSAA.
                    let quality = if lower_name.contains("610m") {
                        StageQualityPref::Low
                    } else {
                        StageQualityPref::Medium
                    };
                    (
                        PerformancePreset::Balanced,
                        mon_res.min(ResolutionTarget::P1080),
                        mon_fps.min(FrameRateTarget::Fps60),
                        quality,
                        0,
                    )
                }
            }
            GpuTier::HighIgpuOrEntryDgpu => {
                // AMD 680M / 780M / 890M, Intel Arc iGPU (130V/140V), GTX 1650 / RTX 3050:
                // Supports 1080P–1440P and up to 90 FPS smoothly.
                let preset = if low_cpu_ram {
                    PerformancePreset::Balanced
                } else if gpu.class == GpuClass::Discrete && total_ram_mb >= 16_384 {
                    PerformancePreset::HighQuality
                } else {
                    PerformancePreset::Balanced
                };
                let res = if low_cpu_ram {
                    mon_res.min(ResolutionTarget::P1080)
                } else {
                    mon_res.min(ResolutionTarget::P1440)
                };
                let fps = if low_cpu_ram {
                    mon_fps.min(FrameRateTarget::Fps60)
                } else {
                    mon_fps.min(FrameRateTarget::Fps90)
                };
                let quality = if res >= ResolutionTarget::P1440 || gpu.class != GpuClass::Discrete {
                    StageQualityPref::Medium
                } else {
                    StageQualityPref::High
                };
                let interp = if fps >= FrameRateTarget::Fps90 { 1 } else { 0 };
                (preset, res, fps, quality, interp)
            }
            GpuTier::MidHighDgpu => {
                // RTX 3060-4070 / 5060-5070, RX 6600-7800 XT / 9060-9070, Arc A750-B580:
                // Full native display resolution up to 4K & full refresh up to 120 FPS!
                let preset = if low_cpu_ram {
                    PerformancePreset::Balanced
                } else {
                    PerformancePreset::HighQuality
                };
                let res = mon_res;
                let fps = if low_cpu_ram {
                    mon_fps.min(FrameRateTarget::Fps60)
                } else {
                    mon_fps
                };
                // At 4K on mid-high dGPU, 2x MSAA already looks pristine while saving ~128 MB VRAM.
                let quality = if res >= ResolutionTarget::P2160 {
                    StageQualityPref::Medium
                } else {
                    StageQualityPref::High
                };
                let interp = if fps >= FrameRateTarget::Fps90 { 1 } else { 0 };
                (preset, res, fps, quality, interp)
            }
            GpuTier::FlagshipDgpu => {
                // RTX 4080-4090 / 5070 Ti-5090, RX 7900 / 9070 XT:
                // Uncompromised native resolution (up to 4K), 4x MSAA, up to 120 FPS.
                let res = mon_res;
                let fps = mon_fps;
                let interp = if fps >= FrameRateTarget::Fps90 { 1 } else { 0 };
                (
                    PerformancePreset::HighQuality,
                    res,
                    fps,
                    StageQualityPref::High,
                    interp,
                )
            }
        }
    }

    /// Resolves `ResolutionTarget::Auto` into a concrete `720P / 1080P / 1440P / 4K` target.
    pub fn resolve_resolution(&self, requested: ResolutionTarget) -> ResolutionTarget {
        match requested {
            ResolutionTarget::Auto => match self.recommended_resolution {
                ResolutionTarget::Auto => ResolutionTarget::P1080,
                concrete => concrete,
            },
            explicit => explicit,
        }
    }

    /// Resolves `FrameRateTarget::Auto` into a concrete FPS value (`30 / 60 / 90 / 120`).
    pub fn resolve_fps(&self, requested: FrameRateTarget, preset: PerformancePreset) -> u32 {
        if matches!(preset, PerformancePreset::HeadlessGrind) {
            return 0;
        }
        match requested {
            FrameRateTarget::Auto => self.recommended_fps.as_fps().unwrap_or(60),
            explicit => explicit.as_fps().unwrap_or(60),
        }
    }

    /// Short GPU + Display descriptor for compact UI pills.
    pub fn gpu_display_summary_zh(&self) -> String {
        let mon = format!(
            "{}×{} {}Hz",
            self.display.width, self.display.height, self.display.refresh_hz
        );
        if let Some(ref gpu) = self.gpu {
            format!(
                "{} ({} · {}) · {}",
                compact_gpu_name(&gpu.name),
                gpu.vendor.label_zh(),
                gpu.class.label_zh(),
                mon
            )
        } else {
            format!(
                "{:.0}G {}核 · {}",
                self.total_ram_mb as f64 / 1024.0,
                self.logical_cores,
                mon
            )
        }
    }

    /// Human-readable Chinese summary suitable for UI banners and logs.
    pub fn summary_zh(&self) -> String {
        let ram_gb = self.total_ram_mb as f64 / 1024.0;
        let gpu_part = if let Some(ref gpu) = self.gpu {
            format!(
                " · {} [{}/{}]",
                compact_gpu_name(&gpu.name),
                gpu.vendor.label_zh(),
                gpu.tier.label_zh()
            )
        } else {
            String::new()
        };
        format!(
            "{ram_gb:.1} GB 内存 · {} 逻辑核心{} · {}×{}@{}Hz · 推荐：{} / {} / {}",
            self.logical_cores,
            gpu_part,
            self.display.width,
            self.display.height,
            self.display.refresh_hz,
            self.recommended_preset.label_zh(),
            self.recommended_resolution.short_label(),
            self.recommended_fps.label_zh(),
        )
    }
}

/// Classifies a GPU from PCI Vendor ID, `GpuClass`, and adapter name into
/// `(GpuVendor, GpuTier)` covering Intel, AMD, NVIDIA, and software drivers.
pub fn classify_gpu(vendor_id: u32, class: GpuClass, adapter_name: &str) -> (GpuVendor, GpuTier) {
    let lower = adapter_name.trim().to_ascii_lowercase();

    // 1. Software / CPU fallback detection takes absolute priority.
    if class == GpuClass::Cpu
        || vendor_id == 0x1414
        || lower.contains("basic render")
        || lower.contains("llvmpipe")
        || lower.contains("swiftshader")
        || lower.contains("software")
        || lower.contains("warp")
    {
        return (GpuVendor::Software, GpuTier::Software);
    }

    // 2. Vendor identification (PCI Vendor ID first, name heuristic fallback).
    let vendor = match vendor_id {
        0x10DE => GpuVendor::Nvidia,
        0x1002 | 0x1022 => GpuVendor::Amd,
        0x8086 => GpuVendor::Intel,
        _ => {
            if lower.contains("nvidia") || lower.contains("geforce") || lower.contains("quadro") {
                GpuVendor::Nvidia
            } else if lower.contains("amd") || lower.contains("radeon") || lower.contains("ati") {
                GpuVendor::Amd
            } else if lower.contains("intel")
                || lower.contains("iris")
                || lower.contains("uhd")
                || lower.contains("arc")
            {
                GpuVendor::Intel
            } else {
                GpuVendor::Other
            }
        }
    };

    // 3. Vendor- and model-specific tier classification.
    let tier = match vendor {
        GpuVendor::Intel => classify_intel_gpu(class, &lower),
        GpuVendor::Amd => classify_amd_gpu(class, &lower),
        GpuVendor::Nvidia => classify_nvidia_gpu(class, &lower),
        GpuVendor::Software => GpuTier::Software,
        GpuVendor::Other => match class {
            GpuClass::Discrete => GpuTier::HighIgpuOrEntryDgpu,
            GpuClass::Integrated => GpuTier::MainstreamIgpu,
            GpuClass::Virtual => GpuTier::EntryIgpu,
            GpuClass::Cpu => GpuTier::Software,
        },
    };

    (vendor, tier)
}

fn classify_intel_gpu(class: GpuClass, lower: &str) -> GpuTier {
    // Intel Arc discrete & modern Meteor/Lunar/Arrow Lake Arc iGPUs
    if lower.contains("arc") {
        if lower.contains("a770")
            || lower.contains("a750")
            || lower.contains("b580")
            || lower.contains("b570")
            || lower.contains("b770")
        {
            return GpuTier::MidHighDgpu;
        }
        // Arc A310/A380/A580 or Arc Graphics / Arc 130V / 140V iGPU
        return GpuTier::HighIgpuOrEntryDgpu;
    }

    // Intel Iris Xe / Iris Plus / modern UHD 730-770 (Alder/Raptor Lake / Rocket Lake)
    if lower.contains("iris")
        || lower.contains("uhd graphics 770")
        || lower.contains("uhd graphics 750")
        || lower.contains("uhd graphics 730")
        || lower.contains("uhd 770")
        || lower.contains("uhd 750")
        || lower.contains("uhd 730")
    {
        return GpuTier::MainstreamIgpu;
    }

    // Older Intel HD Graphics (4000-630) / UHD 600-630 / UHD 710 / Celeron/N100 UHD
    if lower.contains("hd graphics")
        || lower.contains("uhd graphics 6")
        || lower.contains("uhd 6")
        || lower.contains("uhd graphics 710")
        || lower.contains("gma")
        || lower.contains("uhd graphics")
    {
        return GpuTier::EntryIgpu;
    }

    if class == GpuClass::Discrete {
        GpuTier::HighIgpuOrEntryDgpu
    } else {
        GpuTier::MainstreamIgpu
    }
}

fn classify_amd_gpu(class: GpuClass, lower: &str) -> GpuTier {
    // High-performance RDNA2/3/3.5 iGPUs (680M, 780M, 880M, 890M, 8050S, 8060S)
    if lower.contains("680m")
        || lower.contains("780m")
        || lower.contains("880m")
        || lower.contains("890m")
        || lower.contains("8050s")
        || lower.contains("8060s")
    {
        return GpuTier::HighIgpuOrEntryDgpu;
    }

    // Mainstream AMD laptop/APU iGPUs (610M, 660M, 740M, 760M, Vega 6/7/8/10/11)
    if lower.contains("610m")
        || lower.contains("660m")
        || lower.contains("740m")
        || lower.contains("760m")
        || lower.contains("vega 11")
        || lower.contains("vega 10")
        || lower.contains("vega 9")
        || lower.contains("vega 8")
        || lower.contains("vega 7")
        || lower.contains("vega 6")
    {
        return GpuTier::MainstreamIgpu;
    }

    // Entry AMD iGPUs (Vega 2/3, R2/R3/R4/R5/R7, generic integrated Radeon Graphics)
    if class == GpuClass::Integrated {
        if lower.contains("vega 3")
            || lower.contains("vega 2")
            || lower.contains(" r2")
            || lower.contains(" r3")
            || lower.contains(" r4")
            || lower.contains(" r5")
            || lower.contains(" r7")
            || lower.contains("hd ")
        {
            return GpuTier::EntryIgpu;
        }
        return GpuTier::MainstreamIgpu;
    }

    // Discrete AMD Radeon RX lineup
    if lower.contains("7900")
        || lower.contains("9070 xt")
        || lower.contains("6950")
        || lower.contains("6900")
        || lower.contains("6800 xt")
    {
        return GpuTier::FlagshipDgpu;
    }
    if lower.contains("9070")
        || lower.contains("9060")
        || lower.contains("7800")
        || lower.contains("7700")
        || lower.contains("7600")
        || lower.contains("6800")
        || lower.contains("6750")
        || lower.contains("6700")
        || lower.contains("6650")
        || lower.contains("6600")
        || lower.contains("5700")
        || lower.contains("5600")
    {
        return GpuTier::MidHighDgpu;
    }
    if lower.contains("rx ") || class == GpuClass::Discrete {
        return GpuTier::HighIgpuOrEntryDgpu;
    }
    GpuTier::MainstreamIgpu
}

fn classify_nvidia_gpu(class: GpuClass, lower: &str) -> GpuTier {
    if lower.contains("5090")
        || lower.contains("5080")
        || lower.contains("5070 ti")
        || lower.contains("4090")
        || lower.contains("4080")
        || lower.contains("4070 ti")
        || lower.contains("3090")
        || lower.contains("3080")
    {
        return GpuTier::FlagshipDgpu;
    }
    if lower.contains("5070")
        || lower.contains("5060")
        || lower.contains("4070")
        || lower.contains("4060")
        || lower.contains("3070")
        || lower.contains("3060")
        || lower.contains("2080")
        || lower.contains("2070")
        || lower.contains("2060")
    {
        return GpuTier::MidHighDgpu;
    }
    if lower.contains("rtx") || lower.contains("gtx") {
        return GpuTier::HighIgpuOrEntryDgpu;
    }
    if lower.contains("mx") || lower.contains("gt ") {
        return GpuTier::MainstreamIgpu;
    }
    if class == GpuClass::Discrete {
        GpuTier::HighIgpuOrEntryDgpu
    } else {
        GpuTier::MainstreamIgpu
    }
}

fn compact_gpu_name(name: &str) -> String {
    name.replace("(TM)", "")
        .replace("(R)", "")
        .replace("NVIDIA GeForce ", "")
        .replace("AMD Radeon ", "Radeon ")
        .replace("Intel ", "Intel ")
        .replace(" Laptop GPU", "")
        .trim()
        .to_owned()
}

/// Detects the primary display's native pixel resolution and refresh rate.
pub fn detect_primary_display() -> DisplaySpec {
    #[cfg(windows)]
    {
        detect_primary_display_win32().unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        DisplaySpec::default()
    }
}

#[cfg(windows)]
fn detect_primary_display_win32() -> Option<DisplaySpec> {
    use std::mem::{size_of, zeroed};

    const ENUM_CURRENT_SETTINGS: u32 = 0xFFFF_FFFF;

    #[repr(C)]
    struct DevModeW {
        dm_device_name: [u16; 32],
        dm_spec_version: u16,
        dm_driver_version: u16,
        dm_size: u16,
        dm_driver_extra: u16,
        dm_fields: u32,
        // Union block (16 bytes on x64 / x86: POINTL + dmDisplayOrientation + dmDisplayFixedOutput)
        dm_union_pad: [u32; 4],
        dm_color: i16,
        dm_duplex: i16,
        dm_y_resolution: i16,
        dm_tt_option: i16,
        dm_collate: i16,
        dm_form_name: [u16; 32],
        dm_log_pixels: u16,
        dm_bits_per_pel: u32,
        dm_pels_width: u32,
        dm_pels_height: u32,
        dm_display_flags: u32,
        dm_display_frequency: u32,
        dm_icm_method: u32,
        dm_icm_intent: u32,
        dm_media_type: u32,
        dm_dither_type: u32,
        dm_reserved1: u32,
        dm_reserved2: u32,
        dm_panning_width: u32,
        dm_panning_height: u32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn EnumDisplaySettingsW(
            lpsz_device_name: *const u16,
            i_mode_num: u32,
            lp_dev_mode: *mut DevModeW,
        ) -> i32;
    }

    // SAFETY: `DevModeW` matches the Win32 `DEVMODEW` ABI layout (220 bytes), `dm_size` is set
    // to `size_of::<DevModeW>()`, and `lpsz_device_name = NULL` queries the primary display.
    let mut dm: DevModeW = unsafe { zeroed() };
    dm.dm_size = size_of::<DevModeW>() as u16;
    let ok = unsafe { EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut dm) };
    if ok != 0 && dm.dm_pels_width >= 640 && dm.dm_pels_height >= 480 {
        let refresh = if (24..=500).contains(&dm.dm_display_frequency) {
            dm.dm_display_frequency
        } else {
            60
        };
        Some(DisplaySpec {
            width: dm.dm_pels_width,
            height: dm.dm_pels_height,
            refresh_hz: refresh,
        })
    } else {
        None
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
