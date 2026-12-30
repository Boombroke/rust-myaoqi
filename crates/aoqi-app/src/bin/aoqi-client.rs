#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::alloc::{GlobalAlloc, Layout};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use mimalloc::MiMalloc;

struct CountingAlloc;

static BACKEND_ALLOC: MiMalloc = MiMalloc;
static PERF_XRAY_ENABLED: AtomicBool = AtomicBool::new(false);

#[inline(always)]
pub(crate) fn perf_xray_enabled() -> bool {
    PERF_XRAY_ENABLED.load(Ordering::Relaxed)
}

static ALLOC_LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static ALLOC_LIVE_COUNT: AtomicUsize = AtomicUsize::new(0);
static ALLOC_PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);
// Size buckets:
// 0: <=64B, 1: 65..512B, 2: 513..4KB, 3: 4KB..64KB,
// 4: 64KB..256KB, 5: 256KB..1MB, 6: 1MB..4MB, 7: 4MB..16MB, 8: >16MB
static BUCKET_BYTES: [AtomicUsize; 9] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];
static BUCKET_COUNT: [AtomicUsize; 9] = [
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
    AtomicUsize::new(0),
];

// Lock-free fixed table of live huge allocations (>= 512 KB) so `alloc_xray` reports the
// exact top single-allocation sizes without allocating or deadlocking inside GlobalAlloc.
const HUGE_TRACK_THRESHOLD: usize = 512 * 1024;
const HUGE_TABLE_SLOTS: usize = 512;
static HUGE_LOCK: AtomicBool = AtomicBool::new(false);
static mut HUGE_PTRS: [usize; HUGE_TABLE_SLOTS] = [0; HUGE_TABLE_SLOTS];
static mut HUGE_SIZES: [usize; HUGE_TABLE_SLOTS] = [0; HUGE_TABLE_SLOTS];

#[inline(always)]
fn size_bucket(size: usize) -> usize {
    if size <= 64 {
        0
    } else if size <= 512 {
        1
    } else if size <= 4096 {
        2
    } else if size <= 65536 {
        3
    } else if size <= 256 * 1024 {
        4
    } else if size <= 1024 * 1024 {
        5
    } else if size <= 4 * 1024 * 1024 {
        6
    } else if size <= 16 * 1024 * 1024 {
        7
    } else {
        8
    }
}

#[inline]
fn track_huge_insert(ptr: usize, size: usize) {
    if size < HUGE_TRACK_THRESHOLD {
        return;
    }
    if HUGE_LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_ok()
    {
        unsafe {
            let ptrs = &mut *std::ptr::addr_of_mut!(HUGE_PTRS);
            let sizes = &mut *std::ptr::addr_of_mut!(HUGE_SIZES);
            for i in 0..HUGE_TABLE_SLOTS {
                if ptrs[i] == 0 {
                    ptrs[i] = ptr;
                    sizes[i] = size;
                    break;
                }
            }
        }
        HUGE_LOCK.store(false, Ordering::Release);
    }
}

#[inline]
fn track_huge_remove(ptr: usize, size: usize) {
    if size < HUGE_TRACK_THRESHOLD {
        return;
    }
    if HUGE_LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_ok()
    {
        unsafe {
            let ptrs = &mut *std::ptr::addr_of_mut!(HUGE_PTRS);
            let sizes = &mut *std::ptr::addr_of_mut!(HUGE_SIZES);
            for i in 0..HUGE_TABLE_SLOTS {
                if ptrs[i] == ptr {
                    ptrs[i] = 0;
                    sizes[i] = 0;
                    break;
                }
            }
        }
        HUGE_LOCK.store(false, Ordering::Release);
    }
}

#[inline(always)]
fn record_alloc(ptr: *mut u8, size: usize) {
    let live = ALLOC_LIVE_BYTES.fetch_add(size, Ordering::Relaxed) + size;
    ALLOC_LIVE_COUNT.fetch_add(1, Ordering::Relaxed);
    ALLOC_PEAK_BYTES.fetch_max(live, Ordering::Relaxed);
    let b = size_bucket(size);
    BUCKET_BYTES[b].fetch_add(size, Ordering::Relaxed);
    BUCKET_COUNT[b].fetch_add(1, Ordering::Relaxed);
    if size >= HUGE_TRACK_THRESHOLD {
        track_huge_insert(ptr as usize, size);
    }
}

#[inline(always)]
fn record_dealloc(ptr: *mut u8, size: usize) {
    ALLOC_LIVE_BYTES.fetch_sub(size, Ordering::Relaxed);
    ALLOC_LIVE_COUNT.fetch_sub(1, Ordering::Relaxed);
    let b = size_bucket(size);
    BUCKET_BYTES[b].fetch_sub(size, Ordering::Relaxed);
    BUCKET_COUNT[b].fetch_sub(1, Ordering::Relaxed);
    if size >= HUGE_TRACK_THRESHOLD {
        track_huge_remove(ptr as usize, size);
    }
}

unsafe impl GlobalAlloc for CountingAlloc {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { BACKEND_ALLOC.alloc(layout) };
        if PERF_XRAY_ENABLED.load(Ordering::Relaxed) && !ptr.is_null() {
            record_alloc(ptr, layout.size());
        }
        ptr
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { BACKEND_ALLOC.alloc_zeroed(layout) };
        if PERF_XRAY_ENABLED.load(Ordering::Relaxed) && !ptr.is_null() {
            record_alloc(ptr, layout.size());
        }
        ptr
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if PERF_XRAY_ENABLED.load(Ordering::Relaxed) {
            record_dealloc(ptr, layout.size());
        }
        unsafe { BACKEND_ALLOC.dealloc(ptr, layout) };
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_ptr = unsafe { BACKEND_ALLOC.realloc(ptr, layout, new_size) };
        if PERF_XRAY_ENABLED.load(Ordering::Relaxed) && !new_ptr.is_null() {
            record_dealloc(ptr, layout.size());
            record_alloc(new_ptr, new_size);
        }
        new_ptr
    }
}

#[global_allocator]
static GLOBAL_ALLOC: CountingAlloc = CountingAlloc;

pub(crate) fn alloc_xray_summary() -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let live = ALLOC_LIVE_BYTES.load(Ordering::Relaxed) as f64 / MB;
    let peak = ALLOC_PEAK_BYTES.load(Ordering::Relaxed) as f64 / MB;
    let cnt = ALLOC_LIVE_COUNT.load(Ordering::Relaxed);
    let mb = |i: usize| BUCKET_BYTES[i].load(Ordering::Relaxed) as f64 / MB;
    let cn = |i: usize| BUCKET_COUNT[i].load(Ordering::Relaxed);

    // Snapshot top huge live allocation sizes without holding lock during formatting.
    let mut huge_sizes = [0usize; HUGE_TABLE_SLOTS];
    let mut huge_n = 0usize;
    while HUGE_LOCK
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        std::hint::spin_loop();
    }
    unsafe {
        let ptrs = &*std::ptr::addr_of!(HUGE_PTRS);
        let sizes = &*std::ptr::addr_of!(HUGE_SIZES);
        for i in 0..HUGE_TABLE_SLOTS {
            if ptrs[i] != 0 && sizes[i] > 0 {
                huge_sizes[huge_n] = sizes[i];
                huge_n += 1;
            }
        }
    }
    HUGE_LOCK.store(false, Ordering::Release);

    let slice = &mut huge_sizes[..huge_n];
    slice.sort_unstable_by(|a, b| b.cmp(a));
    // Group identical sizes and print top 8 groups.
    let mut groups: Vec<(usize, usize)> = Vec::new();
    for &sz in slice.iter() {
        if let Some(last) = groups.last_mut() {
            if last.0 == sz {
                last.1 += 1;
                continue;
            }
        }
        groups.push((sz, 1));
    }
    groups.sort_unstable_by(|a, b| (b.0 * b.1).cmp(&(a.0 * a.1)));
    let top_huge: Vec<String> = groups
        .iter()
        .take(8)
        .map(|&(sz, c)| {
            if c > 1 {
                format!("{c}x{:.2}MB", sz as f64 / MB)
            } else {
                format!("{:.2}MB", sz as f64 / MB)
            }
        })
        .collect();

    format!(
        "rust_live={live:.1}MB peak={peak:.1}MB allocs={cnt} | <=64B:{:.1}({}), 65-512B:{:.1}({}), 513-4K:{:.1}({}), 4K-64K:{:.1}({}), 64-256K:{:.1}({}), 256K-1M:{:.1}({}), 1-4M:{:.1}({}), 4-16M:{:.1}({}), >16M:{:.1}({}) | top_huge=[{}]",
        mb(0), cn(0),
        mb(1), cn(1),
        mb(2), cn(2),
        mb(3), cn(3),
        mb(4), cn(4),
        mb(5), cn(5),
        mb(6), cn(6),
        mb(7), cn(7),
        mb(8), cn(8),
        top_huge.join(","),
    )
}

pub(crate) fn mimalloc_collect_now() {
    mimalloc::collect(true);
}

pub(crate) fn mimalloc_stats_line() -> String {
    let Some(json) = mimalloc::stats_json() else {
        return "mi_stats=unavailable".to_owned();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json.as_str()) else {
        return "mi_stats=parse_err".to_owned();
    };
    let get_cur_mb = |key: &str| -> f64 {
        val.get(key)
            .and_then(|o| o.get("current"))
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
            / (1024.0 * 1024.0)
    };
    let get_peak_mb = |key: &str| -> f64 {
        val.get(key)
            .and_then(|o| o.get("peak"))
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
            / (1024.0 * 1024.0)
    };
    format!(
        "mi_commit={:.1}MB(pk {:.1}) mi_resv={:.1}MB mi_pages={:.1}MB mi_segs={:.1}MB mi_malloc_norm={:.1}MB mi_huge={:.1}MB",
        get_cur_mb("committed"),
        get_peak_mb("committed"),
        get_cur_mb("reserved"),
        get_cur_mb("pages"),
        get_cur_mb("segments"),
        get_cur_mb("malloc_normal"),
        get_cur_mb("malloc_huge"),
    )
}

#[path = "aoqi_client_app/mod.rs"]
mod aoqi_client_app;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;

/// Unified pure-Rust flagship Aoqi Legend client (single wgpu device + winit +
/// egui 0.38.1 Control Center + embedded pure-Rust Flash engine).
#[derive(Debug, Parser)]
#[command(
    name = "aoqi-client",
    version,
    about = "奥奇传说 · 纯 Rust 旗舰轻量化客户端 (Single-GPU Flash + Control Center)"
)]
struct CliArgs {
    /// Optional runtime root directory containing settings.toml, data/, logs/.
    #[arg(long)]
    root: Option<PathBuf>,

    /// Optional isolated account profile ID (e.g. default, alt_01).
    #[arg(long)]
    account: Option<String>,

    /// Optional initial performance preset override (potato|balanced|high|headless).
    #[arg(long)]
    preset: Option<String>,

    /// Optional root SWF URL override.
    #[arg(long)]
    swf_url: Option<String>,

    /// Optional loopback IPC server port (0 = OS ephemeral port) for launcher/CLI control.
    #[arg(long)]
    ipc_port: Option<u16>,

    /// Optional 256-bit hex session token for authenticating IPC clients.
    #[arg(long)]
    ipc_token: Option<String>,

    /// Automated visual QA mode: capture full rendered composite window PNG and exit cleanly.
    #[arg(long)]
    smoke_screenshot: Option<PathBuf>,

    /// Duration (seconds) to run the live window & engine before capturing smoke screenshot.
    #[arg(long, default_value_t = 5)]
    smoke_seconds: u64,

    /// Optional initial control center tab for visual QA (dashboard|daily|queue|battle|accounts|diagnostics).
    #[arg(long)]
    smoke_tab: Option<String>,

    /// Optional theme override for visual QA (dark|light|neon).
    #[arg(long)]
    smoke_theme: Option<String>,

    /// Force 0-FPS Zen headless grind dashboard during visual QA capture.
    #[arg(long, default_value_t = false)]
    smoke_headless: bool,

    /// Optional official battle replay JSON file (e.g. 222.json) to preload and select.
    #[arg(long)]
    smoke_replay: Option<PathBuf>,

    /// Optional scheduled stage clicks for E2E smoke QA in `960x560` coordinates: `X,Y@SECS` (repeatable).
    #[arg(long = "smoke-click", value_name = "X,Y@SECS")]
    smoke_clicks: Vec<String>,

    /// Optional scheduled read-only Xt command for E2E smoke QA: `EXT/CMD@SECS` (repeatable).
    #[arg(long = "smoke-xt", value_name = "EXT/CMD@SECS")]
    smoke_xts: Vec<String>,

    /// Optional intermediate timestamped QA snapshots: `PATH@SECS` (repeatable, does not exit).
    #[arg(long = "smoke-snap", value_name = "PATH@SECS")]
    smoke_snaps: Vec<String>,

    /// Optional scheduled sidebar toggle timestamps in seconds (repeatable) to test live UI/automation overlay.
    #[arg(long = "smoke-sidebar", value_name = "SECS")]
    smoke_sidebars: Vec<f64>,

    /// Optional initial window size override (`WIDTHxHEIGHT`, e.g. `1920x1080`).
    #[arg(long = "smoke-size", value_name = "WxH")]
    smoke_size: Option<String>,

    /// Launch directly in 1080p cinema/fullscreen mode (`F11`) for visual QA or soak runs.
    #[arg(long, default_value_t = false)]
    smoke_fullscreen: bool,

    /// Optional GPU power preference override (`low` = integrated GPU, `high` = discrete GPU).
    #[arg(long = "gpu-power", value_name = "low|high")]
    gpu_power: Option<String>,

    /// Optional graphics backend override (`auto|vulkan|dx12|opengl|software`).
    #[arg(long = "backend", value_name = "auto|vulkan|dx12|opengl|software")]
    backend: Option<String>,

    /// Optional display/internal resolution override (`auto|720p|1080p|1440p|2k|4k`).
    #[arg(long = "resolution", value_name = "auto|720p|1080p|1440p|4k")]
    resolution: Option<String>,

    /// Optional target frame-rate override (`auto|30|60|90|120`).
    #[arg(long = "fps", value_name = "auto|30|60|90|120")]
    fps: Option<String>,
}

fn main() -> ExitCode {
    if std::env::var_os("AOQI_PERF_XRAY").is_some_and(|v| v != "0") {
        PERF_XRAY_ENABLED.store(true, Ordering::Relaxed);
    }

    // Tune mimalloc v3 for ultra-low Windows PrivateUsage:
    // - Do not eagerly commit huge arenas upfront (saves 500MB–1GB virtual commit!)
    // - Decommit freed OS pages promptly (100 ms purge delay)
    // - Commit mimalloc pages strictly on demand
    mimalloc::option_set(mimalloc::sys::mi_option_arena_eager_commit, 0);
    mimalloc::option_set(mimalloc::sys::mi_option_purge_decommits, 1);
    mimalloc::option_set(mimalloc::sys::mi_option_purge_delay, 100);
    mimalloc::option_set(mimalloc::sys::mi_option_page_commit_on_demand, 1);

    let cli = CliArgs::parse();

    let launch = aoqi_client_app::ClientLaunchArgs {
        root: cli.root,
        account: cli.account,
        preset: cli.preset,
        swf_url: cli.swf_url,
        ipc_port: cli.ipc_port,
        ipc_token: cli.ipc_token,
        smoke_screenshot: cli.smoke_screenshot,
        smoke_seconds: cli.smoke_seconds,
        smoke_tab: cli.smoke_tab,
        smoke_theme: cli.smoke_theme,
        smoke_headless: cli.smoke_headless,
        smoke_replay: cli.smoke_replay,
        smoke_clicks: cli.smoke_clicks,
        smoke_xts: cli.smoke_xts,
        smoke_snaps: cli.smoke_snaps,
        smoke_sidebars: cli.smoke_sidebars,
        smoke_size: cli.smoke_size,
        smoke_fullscreen: cli.smoke_fullscreen,
        gpu_power: cli.gpu_power,
        backend: cli.backend,
        resolution: cli.resolution,
        fps: cli.fps,
    };

    match aoqi_client_app::run(launch) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("aoqi-client fatal error: {err:#}");
            if !std::env::args_os().any(|a| a == "--smoke-screenshot") {
                aoqi_win32::show_error("奥奇传说 · 启动失败", &format!("{err:#}"));
            }
            ExitCode::FAILURE
        }
    }
}
