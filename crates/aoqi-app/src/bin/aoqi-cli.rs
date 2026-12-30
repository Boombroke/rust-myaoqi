//! Comprehensive diagnostics, hardware inspection, live headless Flash probe,
//! H5 CDP probe, official battle replay analyzer, configuration migrator,
//! supervised console runner, and low-spec benchmark CLI (`aoqi-cli`).

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use aoqi_auth::{account_session_path, CookieJarStore};
use aoqi_automation::analyze_battle_json;
use aoqi_cache::AssetCache;
use aoqi_compat::{
    find_page_target, AoqiHostBridge, CdpClient, HostAction, PacketTap, EXTERNAL_INTERFACE_LOG_CAP,
};
use aoqi_config::{AppSettings, HardwareProfile, RuntimePaths, DEFAULT_SWF_URL};
use aoqi_engine::{select_wgpu_descriptors, AoqiFlashEngine, EngineLaunchConfig};
use aoqi_protocol::{
    format_duration_secs, format_mb, BattleSummary, EngineBackendKind, EngineState,
    GraphicsBackendPref, LoginSessionCookie, PerformancePreset, TelemetrySnapshot,
};
use aoqi_supervisor::{LaunchSpec, Supervisor};
use aoqi_telemetry::{redact_sensitive, Logger, TelemetryHistory};
use clap::{Parser, Subcommand, ValueEnum};
use url::Url;

const MB: u64 = 1024 * 1024;
const PROBE_TICK_MS: u64 = 40; // 25 FPS tick cadence
const PROBE_EARLY_EXIT_MIN_SECS: u64 = 2;
const PROBE_MIN_HANDLED_EI_CALLS: usize = 5;
const REPLAY_PREVIEW_TURNS: usize = 15;

#[derive(Debug, Parser)]
#[command(
    name = "aoqi-cli",
    version,
    about = "奥奇传说纯 Rust 套件：诊断、硬件检测、Flash/H5 探针、战报分析、配置迁移与低配基准测试工具"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// 检查运行目录、硬件配置、后端设置、内存限制、缓存统计、账号与 DPAPI 会话状态
    Check {
        /// 指定运行根目录（默认自动探测 settings.toml / config.ini 所在目录）
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,
    },

    /// 输出主机内存、CPU 逻辑核心、推荐性能预设以及可用 wgpu 图形适配器列表
    HwInfo,

    /// 无窗口实时加载奥奇 Flash SWF 并验证 ExternalInterface、回调与缓存
    ProbeFlash {
        /// 指定运行根目录
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,

        /// 最长运行秒数（拦截 showWebLogin 且启动满 2 秒后会提前结束）
        #[arg(long, default_value_t = 15)]
        seconds: u64,

        /// 要探测的 SWF 地址（默认官方 start~20260618.swf）
        #[arg(long, default_value = DEFAULT_SWF_URL)]
        url: String,

        /// 性能预设（potato | balanced | high | headless）
        #[arg(long, value_enum, default_value_t = PresetArg::Balanced)]
        preset: PresetArg,

        /// 加载已保存的 Windows DPAPI 账号会话 Cookie，验证登录后链路与 TCP Socket
        #[arg(long)]
        use_saved_session: bool,

        /// 指定使用哪个账号的 DPAPI 会话（默认 default）
        #[arg(long, default_value = "default")]
        account: String,
    },

    /// 将临时 Cookie JSON 加密写入指定账号的 Windows DPAPI session.dpapi（支持导入后销毁明文）
    ImportSession {
        /// 指定运行根目录
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,

        /// 目标账号 ID（默认 default）
        #[arg(long, default_value = "default")]
        account: String,

        /// 包含 Cookie 列表的临时 JSON 文件路径
        #[arg(long, value_name = "PATH")]
        cookies_json: PathBuf,

        /// 导入并校验 DPAPI 密文成功后，覆写并删除源明文 JSON 文件
        #[arg(long)]
        shred: bool,
    },

    /// 通过 Supervisor 与 CDP 探测官方 H5 备用后端及内置桥接健康状态
    ProbeH5 {
        /// 指定运行根目录
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,

        /// 等待 CDP 页面就绪的最长秒数
        #[arg(long, default_value_t = 30)]
        seconds: u64,
    },

    /// 解析官方奥奇战斗战报 JSON（1019_1_0），输出中文战报摘要或 JSON
    Replay {
        /// 战报 JSON 文件路径（如 222.json / 233.json）
        #[arg(value_name = "PATH")]
        path: PathBuf,

        /// 以紧凑/格式化 JSON 输出结构化 BattleSummary
        #[arg(long)]
        json: bool,
    },

    /// 从 MyPura settings.json（仅非敏感字段）和/或旧版 config.ini 迁移生成 settings.toml
    Migrate {
        /// 指定运行根目录
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,

        /// MyPura settings.json 文件路径
        #[arg(long, value_name = "PATH")]
        mypura: Option<PathBuf>,

        /// 旧版 v1 config.ini 文件路径
        #[arg(long, value_name = "PATH")]
        ini: Option<PathBuf>,
    },

    /// 在控制台运行内存与进程守护 Supervisor，每秒打印实时遥测
    Run {
        /// 指定运行根目录
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,

        /// 指定运行后端（flash | h5 | mock）
        #[arg(long, value_enum)]
        backend: Option<BackendArg>,

        /// 限时运行秒数（省略则持续运行直到熔断或手动中断）
        #[arg(long, value_name = "N")]
        seconds: Option<u64>,

        /// 覆盖软内存上限（MB）
        #[arg(long, value_name = "N")]
        soft_mb: Option<u64>,

        /// 覆盖硬内存上限（MB）
        #[arg(long, value_name = "N")]
        hard_mb: Option<u64>,

        /// 覆盖时间窗口内最大重启次数（熔断阈值）
        #[arg(long, value_name = "N")]
        max_restarts: Option<u32>,

        /// 附加给引擎 / aoqi-mock-engine 的额外命令行参数字符串
        #[arg(long, value_name = "ARGS", allow_hyphen_values = true)]
        mock_args: Option<String>,
    },

    /// 对比测试 HeadlessGrind 0-FPS、Potato wgpu 与 Balanced wgpu 三种模式的耗时与内存占用
    BenchLowspec {
        /// 指定运行根目录
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,

        /// 基准测试总秒数（均分给三种模式，默认 6 秒）
        #[arg(long, default_value_t = 6)]
        seconds: u64,
    },

    /// 1080P60 长时间压测：测量预热后内存斜率、Avg/P95/P99 帧耗时、GPU 纹理缓存回收与 Pura 自动化吞吐
    SoakStress {
        /// 指定运行根目录
        #[arg(long, value_name = "DIR")]
        root: Option<PathBuf>,

        /// 压测持续秒数（默认 30 秒，建议长时间压测使用 60–300 秒）
        #[arg(long, default_value_t = 30)]
        seconds: u64,

        /// 输出分辨率宽度（默认 1920）
        #[arg(long, default_value_t = 1920)]
        width: u32,

        /// 输出分辨率高度（默认 1080）
        #[arg(long, default_value_t = 1080)]
        height: u32,

        /// 目标合成帧率（默认 60 FPS）
        #[arg(long, default_value_t = 60)]
        fps: u32,

        /// 性能预设（potato | balanced | high | headless）
        #[arg(long, value_enum, default_value_t = PresetArg::Potato)]
        preset: PresetArg,

        /// 图形后端偏好（auto | vulkan | dx12 | opengl | software）
        #[arg(long, default_value = "auto")]
        backend: String,

        /// 强制优先低功耗集成显卡（如 AMD 610M / Intel UHD）
        #[arg(long, default_value_t = false)]
        low_power: bool,

        /// 强制优先高性能独立显卡
        #[arg(long, default_value_t = false)]
        high_perf: bool,

        /// 可选导出每秒内存与帧耗时 CSV 文件路径
        #[arg(long, value_name = "PATH")]
        csv: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum PresetArg {
    #[value(name = "potato")]
    Potato,
    #[value(name = "balanced")]
    Balanced,
    #[value(name = "high", alias = "high-quality")]
    High,
    #[value(name = "headless", alias = "headless-grind")]
    Headless,
}

impl From<PresetArg> for PerformancePreset {
    fn from(value: PresetArg) -> Self {
        match value {
            PresetArg::Potato => Self::Potato,
            PresetArg::Balanced => Self::Balanced,
            PresetArg::High => Self::HighQuality,
            PresetArg::Headless => Self::HeadlessGrind,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum BackendArg {
    #[value(name = "flash", alias = "rust-flash")]
    Flash,
    #[value(name = "h5", alias = "h5-fallback")]
    H5,
    #[value(name = "mock")]
    Mock,
}

impl From<BackendArg> for EngineBackendKind {
    fn from(value: BackendArg) -> Self {
        match value {
            BackendArg::Flash => Self::RustFlash,
            BackendArg::H5 => Self::H5Fallback,
            BackendArg::Mock => Self::Mock,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match dispatch(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("[aoqi-cli] 错误: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn dispatch(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Commands::Check { root } => cmd_check(root),
        Commands::HwInfo => cmd_hw_info(),
        Commands::ProbeFlash {
            root,
            seconds,
            url,
            preset,
            use_saved_session,
            account,
        } => cmd_probe_flash(root, seconds, url, preset.into(), use_saved_session, account),
        Commands::ImportSession {
            root,
            account,
            cookies_json,
            shred,
        } => cmd_import_session(root, &account, &cookies_json, shred),
        Commands::ProbeH5 { root, seconds } => cmd_probe_h5(root, seconds),
        Commands::Replay { path, json } => cmd_replay(&path, json),
        Commands::Migrate { root, mypura, ini } => cmd_migrate(root, mypura, ini),
        Commands::Run {
            root,
            backend,
            seconds,
            soft_mb,
            hard_mb,
            max_restarts,
            mock_args,
        } => cmd_run(
            root,
            backend.map(Into::into),
            seconds,
            soft_mb,
            hard_mb,
            max_restarts,
            mock_args,
        ),
        Commands::BenchLowspec { root, seconds } => cmd_bench_lowspec(root, seconds),
        Commands::SoakStress {
            root,
            seconds,
            width,
            height,
            fps,
            preset,
            backend,
            low_power,
            high_perf,
            csv,
        } => cmd_soak_stress(
            root,
            seconds,
            width,
            height,
            fps,
            preset.into(),
            &backend,
            low_power,
            high_perf,
            csv,
        ),
    }
}

// ---------------------------------------------------------------------------
// 1. aoqi-cli check
// ---------------------------------------------------------------------------

fn cmd_check(root: Option<PathBuf>) -> Result<ExitCode> {
    let paths = RuntimePaths::discover(root).context("无法解析运行根目录")?;
    let (settings, created) = AppSettings::load_or_create(&paths).context("加载 settings.toml 失败")?;
    let hw = HardwareProfile::detect();

    println!("============================================================");
    println!(" 奥奇传说纯 Rust 套件 · 环境与配置体检 (aoqi-cli check)");
    println!("============================================================");
    println!("[运行路径]");
    println!("  根目录        : {}", paths.root.display());
    println!(
        "  配置文件      : {} ({})",
        paths.settings_file.display(),
        if created { "首次自动生成" } else { "已加载" }
    );
    println!("  日志目录      : {}", paths.logs_dir.display());
    println!("  数据目录      : {}", paths.data_dir.display());
    println!("  共享缓存目录  : {}", paths.cache_dir.display());
    println!("  战报目录      : {}", paths.replays_dir.display());
    println!("  账号隔离目录  : {}", paths.profiles_dir.display());
    println!(
        "  Flash 客户端  : {} ({})",
        paths.client_exe_path().display(),
        if paths.client_exe_path().is_file() {
            "存在"
        } else {
            "未找到"
        }
    );
    println!(
        "  Mock 引擎     : {} ({})",
        paths.mock_engine_path().display(),
        if paths.mock_engine_path().is_file() {
            "存在"
        } else {
            "未找到"
        }
    );

    println!();
    println!("[硬件画像]");
    println!("  {}", hw.summary_zh());

    println!();
    println!("[引擎与性能预设]");
    println!(
        "  当前后端      : {:?} ({})",
        settings.engine.backend,
        settings.engine.backend.label_zh()
    );
    println!(
        "  性能预设      : {} ({:?})",
        settings.performance.preset.label_zh(),
        settings.performance.preset
    );
    println!(
        "  预设说明      : {}",
        settings.performance.preset.description_zh()
    );
    println!(
        "  图形后端/画质 : {} / {} | 目标帧率 {} FPS | 后台降帧 {} ({} FPS) | 0-FPS 熄屏={}",
        settings.performance.graphics_backend.label_zh(),
        settings.performance.quality.label_zh(),
        settings.performance.target_fps,
        settings.performance.background_sleep,
        settings.performance.background_fps,
        settings.performance.headless_grind_0fps
    );
    println!("  SWF 地址      : {}", settings.engine.swf_url);
    println!("  H5  地址      : {}", settings.engine.h5_url);

    println!();
    println!("[内存保护与熔断]");
    println!("  软上限 (Soft) : {} MB", settings.memory.soft_limit_mb);
    println!("  硬上限 (Hard) : {} MB", settings.memory.hard_limit_mb);
    match settings.job_limit_bytes() {
        Some(bytes) => println!(
            "  Job 硬顶限制  : {} MB (硬上限 + {} MB 余量)",
            bytes / MB,
            settings.memory.job_headroom_mb
        ),
        None => println!("  Job 硬顶限制  : 未启用"),
    }
    println!(
        "  采样/熔断策略 : 每 {} ms 采样，连续 {} 次命中回收，{} 秒内最多重启 {} 次",
        settings.memory.poll_ms,
        settings.memory.sustain_samples,
        settings.memory.restart_window_ms / 1000,
        settings.memory.max_restarts
    );

    println!();
    println!("[本地资源缓存]");
    let account_cache_dir = paths.account_cache_dir(&settings.active_account_id);
    let cache_dir_to_inspect = if account_cache_dir.join("index.json").exists() {
        &account_cache_dir
    } else {
        &paths.cache_dir
    };
    let max_cache_bytes = settings.cache_max_mb.saturating_mul(MB);
    if cache_dir_to_inspect.exists() {
        match AssetCache::open(cache_dir_to_inspect.clone(), max_cache_bytes) {
            Ok(cache) => {
                let stats = cache.stats();
                println!("  缓存目录      : {}", cache_dir_to_inspect.display());
                println!(
                    "  条目/占用     : {} 条 · {:.1} KB / {} MB (命中={}, 未命中={})",
                    stats.entry_count,
                    stats.total_bytes as f64 / 1024.0,
                    stats.max_bytes / MB,
                    stats.hits,
                    stats.misses
                );
            }
            Err(err) => {
                println!(
                    "  缓存目录      : {} (打开失败: {err})",
                    cache_dir_to_inspect.display()
                );
            }
        }
    } else {
        println!(
            "  缓存目录      : {} (尚未初始化 · 0 条 · 上限 {} MB)",
            cache_dir_to_inspect.display(),
            settings.cache_max_mb
        );
    }

    println!();
    println!("[账号与 DPAPI 会话状态]");
    let active_session_path = account_session_path(&paths, &settings.active_account_id);
    let dpapi_file_exists = active_session_path.is_file();
    let dpapi_has_valid_session = if dpapi_file_exists {
        CookieJarStore::load_encrypted(&active_session_path)
            .map(|jar| jar.has_baitian_session())
            .unwrap_or(false)
    } else {
        false
    };
    let accounts_with_dpapi = settings
        .accounts
        .iter()
        .filter(|acc| account_session_path(&paths, &acc.id).is_file())
        .count();

    println!(
        "  已配置账号数  : {} (当前活跃: {})",
        settings.accounts.len(),
        settings.active_account_id
    );
    println!("  DPAPI 文件存在: {}", dpapi_file_exists);
    println!("  DPAPI 会话有效: {}", dpapi_has_valid_session);
    println!(
        "  含会话账号数  : {} / {}",
        accounts_with_dpapi,
        settings.accounts.len()
    );

    println!();
    println!("[配置告警]");
    if settings.warnings.is_empty() {
        println!("  无");
    } else {
        for (idx, w) in settings.warnings.iter().enumerate() {
            println!("  {}. {}", idx + 1, redact_sensitive(w));
        }
    }

    Ok(ExitCode::SUCCESS)
}

// ---------------------------------------------------------------------------
// 2. aoqi-cli hw-info
// ---------------------------------------------------------------------------

fn cmd_hw_info() -> Result<ExitCode> {
    let hw = HardwareProfile::detect();

    println!("============================================================");
    println!(" 硬件与图形适配器检测 (aoqi-cli hw-info)");
    println!("============================================================");
    println!(
        "物理内存 (RAM) : {} MB ({:.1} GB)",
        hw.total_ram_mb,
        hw.total_ram_mb as f64 / 1024.0
    );
    println!("CPU 逻辑核心   : {}", hw.logical_cores);
    println!(
        "推荐性能预设   : {} ({:?})",
        hw.recommended_preset.label_zh(),
        hw.recommended_preset
    );
    println!("预设特性说明   : {}", hw.recommended_preset.description_zh());

    println!();
    println!("[可用 wgpu 图形适配器]");
    let instance = ruffle_render_wgpu::backend::create_wgpu_instance(
        wgpu::Backends::all(),
        wgpu::BackendOptions::default(),
        None,
    );
    let adapters = futures::executor::block_on(instance.enumerate_adapters(wgpu::Backends::all()));

    if adapters.is_empty() {
        println!("  (未枚举到任何可用的 wgpu 适配器，将自动回退至软件渲染或无头模式)");
    } else {
        println!(
            "  {:<4} {:<42} {:<10} {:<16}",
            "序号", "适配器名称", "图形后端", "设备类型"
        );
        println!("  {}", "-".repeat(76));
        for (idx, adapter) in adapters.iter().enumerate() {
            let info = adapter.get_info();
            let name = if info.name.trim().is_empty() {
                format!("{:?} Adapter", info.device_type)
            } else {
                info.name.clone()
            };
            println!(
                "  {:<4} {:<42} {:<10} {:<16}",
                idx + 1,
                truncate_display(&name, 40),
                info.backend.to_str(),
                format!("{:?}", info.device_type)
            );
        }
    }

    Ok(ExitCode::SUCCESS)
}

// ---------------------------------------------------------------------------
// 3. aoqi-cli probe-flash
// ---------------------------------------------------------------------------

fn cmd_probe_flash(
    root: Option<PathBuf>,
    seconds: u64,
    swf_url: String,
    preset: PerformancePreset,
    use_saved_session: bool,
    account: String,
) -> Result<ExitCode> {
    let paths = RuntimePaths::discover(root).context("无法解析运行根目录")?;
    let (mut settings, _) = AppSettings::load_or_create(&paths).unwrap_or_else(|_| {
        let mut s = AppSettings::default();
        s.normalize();
        (s, false)
    });
    settings.apply_preset(preset);

    let initial_cookies = if use_saved_session {
        let session_path = account_session_path(&paths, &account);
        let jar = CookieJarStore::load_encrypted(&session_path).with_context(|| {
            format!(
                "加载账号 '{account}' 的 DPAPI 会话失败 ({})",
                session_path.display()
            )
        })?;
        jar.all_cookies().to_vec()
    } else {
        Vec::new()
    };

    let probe_root = paths.data_dir.join("probe_flash");
    let probe_cache_dir = probe_root.join("cache");
    let probe_save_dir = probe_root.join("save");
    fs::create_dir_all(&probe_cache_dir).context("创建 probe_flash 缓存目录失败")?;
    fs::create_dir_all(&probe_save_dir).context("创建 probe_flash 存档目录失败")?;

    let cache = AssetCache::open(
        probe_cache_dir.clone(),
        settings.cache_max_mb.saturating_mul(MB),
    )
    .context("打开隔离 AssetCache 失败")?;
    let logger = Logger::new(&paths.logs_dir, settings.log_max_mb)
        .unwrap_or_else(|_| Logger::in_memory());

    let base_url = derive_base_url_for_swf(&swf_url, &settings.engine.base_url);
    let page_url = settings.engine.referer.clone();

    let bridge = AoqiHostBridge::with_urls(&page_url, &base_url, cache.clone(), logger.clone());
    let packet_tap = PacketTap::new();

    let mut cfg = EngineLaunchConfig::from_settings(
        &settings,
        probe_save_dir,
        probe_cache_dir,
        initial_cookies.clone(),
    );
    cfg.swf_url = swf_url.clone();
    cfg.base_url = base_url;
    cfg.page_url = page_url;
    cfg.muted = true;

    println!("============================================================");
    println!(" 实时无头 Flash 引擎探针 (aoqi-cli probe-flash)");
    println!("============================================================");
    println!("  SWF 地址  : {}", sanitize_url_for_display(&swf_url));
    println!(
        "  运行预设  : {} ({:?}) | 最长 {} 秒 | 40 ms (25 FPS) 步进",
        preset.label_zh(),
        preset,
        seconds.max(1)
    );
    if use_saved_session {
        println!(
            "  已载入会话: account={} | DPAPI Cookies={} 条 (值已脱敏)",
            account,
            initial_cookies.len()
        );
    }

    let mut engine = AoqiFlashEngine::new_headless_probe(
        cfg,
        bridge.clone(),
        packet_tap.clone(),
        cache.clone(),
        logger,
    )
    .context("创建 AoqiFlashEngine::new_headless_probe 失败")?;

    let max_duration = Duration::from_secs(seconds.max(1));
    let min_early_stop = Duration::from_secs(PROBE_EARLY_EXIT_MIN_SECS);
    let tick_interval = Duration::from_millis(PROBE_TICK_MS);

    let start = Instant::now();
    let mut ticks: u64 = 0;
    let mut saw_frame = false;
    let mut open_web_login: Option<(String, String)> = None;
    let mut unique_methods = BTreeSet::new();
    let mut invoked_as_callbacks = BTreeSet::new();
    let mut observed_sockets = BTreeSet::new();
    let mut stopped_early = false;

    while start.elapsed() < max_duration {
        let report = engine.tick_and_render(PROBE_TICK_MS as f64, false);
        ticks += 1;

        if report.current_frame.is_some() {
            saw_frame = true;
        }
        for cb in report.invoked_callbacks {
            invoked_as_callbacks.insert(cb);
        }
        for (h, p) in engine.active_socket_endpoints() {
            observed_sockets.insert(format!("{h}:{p}"));
        }

        for action in report.ui_actions {
            if let HostAction::OpenWebLogin { url, kind } = action {
                if open_web_login.is_none() {
                    open_web_login = Some((kind, url));
                }
            }
        }

        for entry in bridge.recent_calls() {
            unique_methods.insert(entry.method);
        }

        if !use_saved_session && open_web_login.is_some() && start.elapsed() >= min_early_stop {
            stopped_early = true;
            break;
        }

        let next_tick_at = start + tick_interval.saturating_mul(ticks.min(u32::MAX as u64) as u32);
        let now = Instant::now();
        if next_tick_at > now {
            thread::sleep((next_tick_at - now).min(tick_interval));
        }
    }

    let elapsed = start.elapsed();
    let recent_calls = bridge.recent_calls();
    let total_ei_calls = recent_calls.len();
    let handled_ei_calls = recent_calls.iter().filter(|c| c.handled).count();
    let unhandled_ei_calls = total_ei_calls.saturating_sub(handled_ei_calls);
    let unhandled_methods: BTreeSet<String> = recent_calls
        .iter()
        .filter(|c| !c.handled)
        .map(|c| c.method.clone())
        .collect();
    for entry in &recent_calls {
        unique_methods.insert(entry.method.clone());
    }

    let callbacks = engine.registered_callbacks();
    let cache_stats = cache.stats();
    let tap_stats = packet_tap.stats();
    let recent_pkts = packet_tap.recent_packets();
    let live_sockets = engine.active_socket_endpoints();
    let download_err = engine.last_download_error();
    let mem = aoqi_win32::sample_current_process().ok();

    println!();
    println!("[探针执行统计]");
    println!(
        "  运行耗时 / Ticks : {:.2}s / {} ticks{}",
        elapsed.as_secs_f64(),
        ticks,
        if stopped_early {
            " (已拦截 showWebLogin 并满足 2s 条件，提前完成)"
        } else {
            ""
        }
    );
    println!(
        "  SWF 加载状态     : {}",
        match &download_err {
            Some(err) => format!("失败 ({})", redact_sensitive(err)),
            None if saw_frame || engine.is_playing() => "已加载并运行".to_owned(),
            None => "未检测到有效帧".to_owned(),
        }
    );
    println!(
        "  ExternalInterface: 总计 {}{} 次 (已处理 {}, 未处理 {})",
        total_ei_calls,
        if total_ei_calls >= EXTERNAL_INTERFACE_LOG_CAP {
            "+"
        } else {
            ""
        },
        handled_ei_calls,
        unhandled_ei_calls
    );
    if !unhandled_methods.is_empty() {
        let list: Vec<&str> = unhandled_methods.iter().map(String::as_str).collect();
        println!("  未处理 EI 方法   : {}", list.join(", "));
    }

    if unique_methods.is_empty() {
        println!("  唯一 EI 方法     : (无)");
    } else {
        let list: Vec<&str> = unique_methods.iter().map(String::as_str).collect();
        println!("  唯一 EI 方法 ({}): {}", list.len(), list.join(", "));
    }
    if use_saved_session && !recent_calls.is_empty() {
        println!("  EI 调用明细 (已脱敏):");
        for (i, c) in recent_calls.iter().enumerate() {
            println!(
                "    {:02}. [{}] {}({}) => {}",
                i + 1,
                if c.handled { "OK" } else { "NO" },
                c.method,
                c.args_summary,
                c.result_summary
            );
        }
    }

    match &open_web_login {
        Some((kind, raw_url)) => {
            println!(
                "  OpenWebLogin     : 已拦截 (kind={}, target={})",
                kind,
                sanitize_url_for_display(raw_url)
            );
        }
        None => {
            println!("  OpenWebLogin     : 未触发");
        }
    }

    if callbacks.is_empty() {
        println!("  AS 注册回调      : (无)");
    } else {
        println!("  AS 注册回调 ({}) : {}", callbacks.len(), callbacks.join(", "));
    }
    if !invoked_as_callbacks.is_empty() {
        let list: Vec<&str> = invoked_as_callbacks.iter().map(String::as_str).collect();
        println!("  宿主触发回调 ({}): {}", list.len(), list.join(", "));
    }
    if !observed_sockets.is_empty() || !live_sockets.is_empty() {
        let all_eps: Vec<&str> = observed_sockets.iter().map(String::as_str).collect();
        println!(
            "  TCP Socket 端点  : 历史 [{}] | 当前活跃 {} 个",
            all_eps.join(", "),
            live_sockets.len()
        );
    } else {
        println!("  TCP Socket 端点  : (无)");
    }
    println!(
        "  PacketTap 统计   : IN={}B/{}帧 | OUT={}B/{}帧 | Xt解码={} | 忽略帧={} | 溢出={}",
        tap_stats.inbound_bytes,
        tap_stats.inbound_frames,
        tap_stats.outbound_bytes,
        tap_stats.outbound_frames,
        tap_stats.decoded_packets,
        tap_stats.ignored_frames,
        tap_stats.buffer_overflows
    );
    if !recent_pkts.is_empty() {
        let preview: Vec<String> = recent_pkts
            .iter()
            .take(15)
            .map(|p| format!("{:?}:{}/{}", p.direction, p.ext, p.cmd))
            .collect();
        println!("  Xt 协议包预览    : {}", preview.join(", "));
    }

    println!(
        "  AssetCache 统计  : 命中={}, 未命中={}, 条目={}, 占用={:.1} KB",
        cache_stats.hits,
        cache_stats.misses,
        cache_stats.entry_count,
        cache_stats.total_bytes as f64 / 1024.0
    );

    if let Some(sample) = mem {
        println!(
            "  当前进程内存     : Private={} MB | WorkingSet={} MB | PeakWS={} MB",
            format_mb(sample.private_bytes),
            format_mb(sample.working_set_bytes),
            format_mb(sample.peak_working_set_bytes)
        );
    } else {
        println!("  当前进程内存     : (采样不可用)");
    }

    let swf_loaded = download_err.is_none() && (saw_frame || handled_ei_calls >= PROBE_MIN_HANDLED_EI_CALLS);
    let passed = swf_loaded && handled_ei_calls >= PROBE_MIN_HANDLED_EI_CALLS;

    println!();
    if passed {
        println!(
            "[结论] PASS — SWF 已加载且成功处理 {} 次 ExternalInterface 调用 (阈值 >= {})。",
            handled_ei_calls, PROBE_MIN_HANDLED_EI_CALLS
        );
        Ok(ExitCode::SUCCESS)
    } else {
        println!(
            "[结论] FAIL — SWF 加载={}，已处理 ExternalInterface 调用={} (要求 >= {})。",
            swf_loaded, handled_ei_calls, PROBE_MIN_HANDLED_EI_CALLS
        );
        Ok(ExitCode::FAILURE)
    }
}

#[derive(serde::Deserialize)]
struct RawImportCookie {
    name: String,
    value: String,
    #[serde(default = "default_cookie_domain")]
    domain: String,
    #[serde(default = "default_cookie_path")]
    path: String,
}

fn default_cookie_domain() -> String {
    ".100bt.com".to_owned()
}

fn default_cookie_path() -> String {
    "/".to_owned()
}

fn cmd_import_session(
    root: Option<PathBuf>,
    account: &str,
    cookies_json: &Path,
    shred: bool,
) -> Result<ExitCode> {
    let paths = RuntimePaths::discover(root).context("无法解析运行根目录")?;
    paths.ensure_base_dirs().context("初始化运行目录失败")?;

    let raw = fs::read_to_string(cookies_json)
        .with_context(|| format!("读取临时 Cookie JSON 失败: {}", cookies_json.display()))?;
    let parsed_list: Vec<RawImportCookie> = if let Ok(list) = serde_json::from_str(&raw) {
        list
    } else {
        let val: serde_json::Value =
            serde_json::from_str(&raw).context("解析 Cookie JSON 失败")?;
        let arr = val
            .get("cookies")
            .cloned()
            .ok_or_else(|| anyhow!("Cookie JSON 须为数组或包含 cookies 字段的对象"))?;
        serde_json::from_value(arr).context("解析 cookies 字段数组失败")?
    };

    let mut jar = CookieJarStore::new();
    let mut imported_names = Vec::new();
    for item in parsed_list {
        let domain_lower = item.domain.trim().to_ascii_lowercase();
        let allowed = domain_lower.ends_with("100bt.com")
            || domain_lower.ends_with("9aoqi.com")
            || domain_lower.is_empty();
        if !allowed || item.name.trim().is_empty() {
            continue;
        }
        imported_names.push(item.name.clone());
        jar.set_cookie(LoginSessionCookie {
            name: item.name,
            value: item.value,
            domain: if item.domain.trim().is_empty() {
                ".100bt.com".to_owned()
            } else {
                item.domain
            },
            path: if item.path.trim().is_empty() {
                "/".to_owned()
            } else {
                item.path
            },
        });
    }

    if jar.is_empty() {
        bail!("未在 JSON 中找到有效的 .100bt.com / .9aoqi.com Cookie");
    }

    let session_path = account_session_path(&paths, account);
    jar.save_encrypted(&session_path).with_context(|| {
        format!(
            "写入 Windows DPAPI 加密会话失败: {}",
            session_path.display()
        )
    })?;

    // Verify DPAPI round-trip immediately and confirm ciphertext is non-empty.
    let verified = CookieJarStore::load_encrypted(&session_path)
        .context("回读校验 DPAPI 会话失败")?;

    if shred {
        let file_len = fs::metadata(cookies_json).map(|m| m.len() as usize).unwrap_or(0);
        if file_len > 0 {
            let _ = fs::write(cookies_json, vec![0u8; file_len]);
        }
        fs::remove_file(cookies_json).with_context(|| {
            format!("删除临时明文 Cookie 文件失败: {}", cookies_json.display())
        })?;
    }

    println!("============================================================");
    println!(" Windows DPAPI 会话导入完成 (aoqi-cli import-session)");
    println!("============================================================");
    println!("  账号 ID       : {account}");
    println!("  密文路径      : {}", session_path.display());
    println!("  导入 Cookie 数: {} 条 (全部已 DPAPI 加密)", verified.len());
    println!("  Cookie 键名   : {}", imported_names.join(", "));
    println!("  百田主会话有效: {}", verified.has_baitian_session());
    println!("  明文文件销毁  : {}", if shred { "已覆写并删除" } else { "未启用 --shred" });
    Ok(ExitCode::SUCCESS)
}

// ---------------------------------------------------------------------------
// 4. aoqi-cli probe-h5
// ---------------------------------------------------------------------------

fn cmd_probe_h5(root: Option<PathBuf>, seconds: u64) -> Result<ExitCode> {
    let paths = RuntimePaths::discover(root).context("无法解析运行根目录")?;
    let (mut settings, _) = AppSettings::load_or_create(&paths).context("加载 settings.toml 失败")?;
    settings.engine.backend = EngineBackendKind::H5Fallback;
    settings.normalize();

    let spec = LaunchSpec::h5_fallback(&settings, &paths, &settings.active_account_id);
    if !spec.executable.is_file() {
        bail!(
            "未找到 H5 浏览器可执行文件: {}，请检查 settings.toml 中 engine.browser_path",
            spec.executable.display()
        );
    }

    let logger = Logger::new(&paths.logs_dir, settings.log_max_mb)
        .unwrap_or_else(|_| Logger::in_memory());
    let debug_port = settings.engine.h5_debug_port;

    println!("============================================================");
    println!(" 官方 H5 备用后端 CDP 探针 (aoqi-cli probe-h5)");
    println!("============================================================");
    println!("  浏览器路径 : {}", spec.executable.display());
    println!("  目标地址   : {}", sanitize_url_for_display(&settings.engine.h5_url));
    println!("  CDP 端口   : 127.0.0.1:{} | 超时 {} 秒", debug_port, seconds.max(1));

    let mut supervisor = Supervisor::spawn(spec, settings.clone(), paths, logger, None, true);
    let deadline = Instant::now() + Duration::from_secs(seconds.max(1));
    let mut last_err = String::new();
    let mut exit_code = ExitCode::FAILURE;

    while Instant::now() < deadline {
        let snap = supervisor.snapshot();
        if snap.state == EngineState::Failed {
            last_err = snap
                .last_error
                .unwrap_or_else(|| snap.last_message.clone());
            break;
        }

        match find_page_target(debug_port) {
            Ok(target) => {
                println!(
                    "  已发现页面 : title=\"{}\" | url={}",
                    target.title,
                    sanitize_url_for_display(&target.url)
                );
                match CdpClient::connect_ws_url(&target.ws_url) {
                    Ok(mut cdp) => {
                        let ready_state = cdp
                            .evaluate_json("document.readyState")
                            .unwrap_or_else(|_| "unknown".to_owned());
                        match cdp.install_h5_bridge() {
                            Ok(bridge_json) => {
                                let safe_bridge = redact_sensitive(&bridge_json);
                                let latest = supervisor.snapshot();
                                println!("  页面就绪态 : {ready_state}");
                                println!(
                                    "  H5 桥接快照: {}",
                                    truncate_display(&safe_bridge, 240)
                                );
                                println!(
                                    "  守护遥测   : state={:?} | pid={} | private={} MB | ws={} MB",
                                    latest.state,
                                    latest
                                        .pid
                                        .map(|p| p.to_string())
                                        .unwrap_or_else(|| "-".to_owned()),
                                    format_mb(latest.memory.private_bytes),
                                    format_mb(latest.memory.working_set_bytes)
                                );
                                let _ = cdp.close();
                                exit_code = ExitCode::SUCCESS;
                                break;
                            }
                            Err(err) => {
                                last_err = format!("注入 H5_BRIDGE_JS 失败: {err}");
                                let _ = cdp.close();
                            }
                        }
                    }
                    Err(err) => {
                        last_err = format!("CDP WebSocket 连接失败: {err}");
                    }
                }
            }
            Err(err) => {
                last_err = format!("等待 /json/list 页面目标: {err}");
            }
        }

        thread::sleep(Duration::from_millis(500));
    }

    supervisor.shutdown();

    if exit_code == ExitCode::SUCCESS {
        println!("[结论] PASS — H5 CDP 通道与桥接脚本探测成功。");
    } else {
        println!(
            "[结论] FAIL — H5 CDP 探测失败: {}",
            redact_sensitive(&last_err)
        );
    }

    Ok(exit_code)
}

// ---------------------------------------------------------------------------
// 5. aoqi-cli replay
// ---------------------------------------------------------------------------

fn cmd_replay(path: &Path, as_json: bool) -> Result<ExitCode> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("读取战报文件失败: {}", path.display()))?;
    let summary = analyze_battle_json(&raw)
        .map_err(|e| anyhow!("解析战报 JSON 失败 ({}): {e}", path.display()))?;

    if as_json {
        let formatted = serde_json::to_string_pretty(&summary).context("序列化战报摘要 JSON 失败")?;
        println!("{formatted}");
    } else {
        print!("{}", format_battle_summary_zh(&summary));
    }

    Ok(ExitCode::SUCCESS)
}

fn format_battle_summary_zh(summary: &BattleSummary) -> String {
    let mut out = String::new();
    let win_text = match summary.victory_a {
        Some(true) => "A 方胜利",
        Some(false) => "B 方胜利",
        None => "未确认",
    };
    let activity_text = summary
        .activity_id
        .map(|id| id.to_string())
        .unwrap_or_else(|| "-".to_owned());
    let player_a = if summary.player_a.is_empty() {
        "(未知我方)"
    } else {
        summary.player_a.as_str()
    };
    let player_b = if summary.player_b.is_empty() {
        "(未知敌方)"
    } else {
        summary.player_b.as_str()
    };

    out.push_str("========================================================================\n");
    out.push_str(" 奥奇传说战斗战报分析 (aoqi-cli replay)\n");
    out.push_str("========================================================================\n");
    out.push_str(&format!(
        " 战报编号 (Battle ID) : {}   | 指令: {}\n",
        summary.battle_id, summary.cmd
    ));
    out.push_str(&format!(
        " 活动编号 (Activity)  : {}   | 胜负: {}（原始标志 {}）\n",
        activity_text, win_text, summary.win_flag.map_or_else(|| "-".into(), |w| w.to_string())
    ));
    out.push_str(&format!(" 对阵双方 (A vs B)    : {}  VS  {}\n", player_a, player_b));
    let alive = |s: Option<aoqi_protocol::TeamSurvival>| {
        s.map_or_else(|| "未确认".into(), |t| format!("{}/{}", t.alive, t.total))
    };
    out.push_str(&format!(" 初始阵容存活 (A vs B): {}  VS  {}\n",
        alive(summary.survival_a), alive(summary.survival_b)));
    out.push_str(&format!(
        " 战报分段 / 行动数    : {} 段 / {} 次行动\n",
        summary.rounds, summary.total_actions
    ));
    out.push_str(&format!(
        " 总伤害 (A vs B)      : {}  VS  {}\n",
        format_with_commas(summary.total_damage_dealt_a),
        format_with_commas(summary.total_damage_dealt_b)
    ));
    out.push_str(&format!(
        " 暴击 / 格挡 / Buff池 : 暴击 {} 次 | 格挡 {} 次 | Buff 池 {} 项\n",
        summary.crit_hits, summary.block_hits, summary.buff_pool_count
    ));
    out.push_str("------------------------------------------------------------------------\n");

    let shown = summary.turn_log.len().min(REPLAY_PREVIEW_TURNS);
    out.push_str(&format!(
        " 前 {} 条行动明细 (共 {} 条):\n",
        shown,
        summary.turn_log.len()
    ));
    out.push_str(&format!(
        " {:<4} {:<5} {:<6} {:<16} {:<10} {:<10} {:<5} {:>14}  {}\n",
        "#", "分段", "阵营", "行动方", "角色ID", "技能ID", "命中", "总伤害", "标记"
    ));
    out.push_str(" ----------------------------------------------------------------------\n");

    if summary.turn_log.is_empty() {
        out.push_str(" (无行动记录)\n");
    } else {
        for (idx, turn) in summary.turn_log.iter().take(REPLAY_PREVIEW_TURNS).enumerate() {
            let side = match turn.actor_side {
                0 => "我方A",
                1 => "敌方B",
                _ => "未知",
            };
            let owner = if turn.actor_owner.is_empty() {
                "-"
            } else {
                turn.actor_owner.as_str()
            };
            let actor_id = turn
                .actor_id
                .map(|v| v.to_string())
                .unwrap_or_else(|| "-".to_owned());
            let skill_id = turn
                .skill_id
                .map(|v| v.to_string())
                .unwrap_or_else(|| "-".to_owned());
            let mut tags = Vec::new();
            if turn.had_crit {
                tags.push("暴击");
            }
            if turn.had_block {
                tags.push("格挡");
            }
            let tag_str = if tags.is_empty() {
                "-".to_owned()
            } else {
                tags.join("/")
            };

            out.push_str(&format!(
                " {:<4} R{:<4} {:<6} {:<16} {:<10} {:<10} {:<5} {:>14}  {}\n",
                idx + 1,
                turn.round_index + 1,
                side,
                truncate_display(owner, 14),
                actor_id,
                skill_id,
                turn.targets_hit,
                format_with_commas(turn.total_damage),
                tag_str
            ));
        }
        if summary.turn_log.len() > REPLAY_PREVIEW_TURNS {
            out.push_str(&format!(
                " ... 其余 {} 条行动已省略（可用 --json 查看完整结构）\n",
                summary.turn_log.len() - REPLAY_PREVIEW_TURNS
            ));
        }
    }
    out.push_str("========================================================================\n");
    out
}

// ---------------------------------------------------------------------------
// 6. aoqi-cli migrate
// ---------------------------------------------------------------------------

fn cmd_migrate(
    root: Option<PathBuf>,
    mypura: Option<PathBuf>,
    ini: Option<PathBuf>,
) -> Result<ExitCode> {
    let paths = RuntimePaths::discover(root).context("无法解析运行根目录")?;

    let effective_ini = match ini {
        Some(p) => Some(p),
        None if mypura.is_none() && paths.legacy_ini_file.is_file() => {
            Some(paths.legacy_ini_file.clone())
        }
        None => None,
    };

    if mypura.is_none() && effective_ini.is_none() {
        bail!(
            "未指定迁移来源且根目录未发现 config.ini；请通过 --mypura <settings.json> 和/或 --ini <config.ini> 指定"
        );
    }

    let mut settings = if paths.settings_file.is_file() {
        let (loaded, _) = AppSettings::load_or_create(&paths)
            .with_context(|| format!("读取现有 {} 失败", paths.settings_file.display()))?;
        loaded
    } else {
        let mut s = AppSettings::default();
        s.apply_hardware_profile(&HardwareProfile::detect());
        s
    };
    settings.warnings.clear();

    let mut imported_sources = Vec::new();

    if let Some(ini_path) = effective_ini {
        let ini_text = fs::read_to_string(&ini_path)
            .with_context(|| format!("读取 legacy config.ini 失败: {}", ini_path.display()))?;
        settings.import_legacy_ini(&ini_text);
        imported_sources.push(format!("legacy config.ini ({})", ini_path.display()));
    }

    let mut mypura_groups: Option<usize> = None;
    if let Some(mypura_path) = mypura {
        let json_text = fs::read_to_string(&mypura_path)
            .with_context(|| format!("读取 MyPura settings.json 失败: {}", mypura_path.display()))?;
        let groups = settings
            .import_mypura_json(&json_text)
            .map_err(|e| anyhow!("导入 MyPura settings.json 失败: {e}"))?;
        mypura_groups = Some(groups);
        imported_sources.push(format!(
            "MyPura settings.json ({}，共导入 {} 组非敏感配置)",
            mypura_path.display(),
            groups
        ));
    }

    settings.normalize();
    settings
        .save(&paths.settings_file)
        .with_context(|| format!("保存 {} 失败", paths.settings_file.display()))?;

    println!("============================================================");
    println!(" 配置迁移完成 (aoqi-cli migrate)");
    println!("============================================================");
    println!("  输出文件      : {}", paths.settings_file.display());
    for src in &imported_sources {
        println!("  迁移来源      : {src}");
    }
    if mypura_groups.is_some() {
        println!("  安全说明      : 已严格跳过所有 Cookie / Token / 密码 / 账号凭据字段");
    }
    println!();
    println!("[迁移后关键配置摘要]");
    println!(
        "  运行后端      : {:?} ({})",
        settings.engine.backend,
        settings.engine.backend.label_zh()
    );
    println!(
        "  性能预设      : {} | 目标帧率 {} FPS | 画质 {} | 变速 {}x",
        settings.performance.preset.label_zh(),
        settings.performance.target_fps,
        settings.performance.quality.as_str(),
        settings.performance.speed
    );
    println!(
        "  战斗与日常    : {} | 日常预设 {} 项 | 刷关队列 {} 阶段 | 自动存战报={}",
        settings.game.battle_mode.label_zh(),
        settings.daily_preset.items.len(),
        settings.queue.stages.len(),
        settings.strategy.auto_save_matched_replays
    );
    println!(
        "  内存阈值      : 软上限 {} MB | 硬上限 {} MB | 最大重启 {} 次",
        settings.memory.soft_limit_mb,
        settings.memory.hard_limit_mb,
        settings.memory.max_restarts
    );
    println!("  SWF 地址      : {}", settings.engine.swf_url);

    println!();
    println!("[迁移告警]");
    if settings.warnings.is_empty() {
        println!("  无");
    } else {
        for (idx, w) in settings.warnings.iter().enumerate() {
            println!("  {}. {}", idx + 1, redact_sensitive(w));
        }
    }

    Ok(ExitCode::SUCCESS)
}

// ---------------------------------------------------------------------------
// 7. aoqi-cli run
// ---------------------------------------------------------------------------

fn cmd_run(
    root: Option<PathBuf>,
    backend: Option<EngineBackendKind>,
    seconds: Option<u64>,
    soft_mb: Option<u64>,
    hard_mb: Option<u64>,
    max_restarts: Option<u32>,
    mock_args: Option<String>,
) -> Result<ExitCode> {
    let paths = RuntimePaths::discover(root).context("无法解析运行根目录")?;
    let (mut settings, _) = AppSettings::load_or_create(&paths).context("加载 settings.toml 失败")?;

    if let Some(b) = backend {
        settings.engine.backend = b;
    }
    if let Some(s) = soft_mb {
        settings.memory.soft_limit_mb = s;
    }
    if let Some(h) = hard_mb {
        settings.memory.hard_limit_mb = h;
        if soft_mb.is_none() && settings.memory.soft_limit_mb >= h {
            settings.memory.soft_limit_mb = h.saturating_sub(128).max(128);
        }
    }
    if let Some(m) = max_restarts {
        settings.memory.max_restarts = m;
    }
    settings.normalize();

    let mut spec = LaunchSpec::from_settings(
        &settings,
        &paths,
        &settings.active_account_id,
        None,
        None,
    );
    if let Some(extra) = mock_args {
        let parsed = AppSettings::split_args(&extra);
        if !parsed.is_empty() {
            spec = spec.with_extra_args(parsed);
        }
    }

    let logger = Logger::new(&paths.logs_dir, settings.log_max_mb)
        .unwrap_or_else(|_| Logger::in_memory());
    let history = TelemetryHistory::new();

    println!("============================================================");
    println!(" 控制台守护运行模式 (aoqi-cli run)");
    println!("============================================================");
    println!(
        "  后端 / 程序   : {:?} ({}) -> {}",
        spec.backend,
        spec.backend_label_zh(),
        spec.executable.display()
    );
    println!("  启动参数      : {}", spec.sanitized_args().join(" "));
    println!(
        "  内存阈值      : soft={} MB | hard={} MB | max_restarts={} | poll={} ms | grace={} ms",
        settings.memory.soft_limit_mb,
        settings.memory.hard_limit_mb,
        settings.memory.max_restarts,
        settings.memory.poll_ms,
        settings.memory.grace_ms
    );
    if let Some(secs) = seconds {
        println!("  计划运行时长  : {} 秒", secs);
    } else {
        println!("  计划运行时长  : 持续运行（直到熔断或 Ctrl+C）");
    }
    println!("------------------------------------------------------------");

    let mut supervisor = Supervisor::spawn(
        spec,
        settings,
        paths,
        logger,
        Some(history),
        true,
    );

    let start = Instant::now();
    let deadline = seconds.map(|s| start + Duration::from_secs(s));
    let mut next_print = Instant::now();
    let mut failed = false;

    loop {
        let now = Instant::now();
        let snap = supervisor.snapshot();

        if now >= next_print {
            let line = format_telemetry_line(start.elapsed().as_secs(), &snap);
            println!("{line}");
            let _ = io::stdout().flush();
            next_print = now + Duration::from_secs(1);
        }

        if snap.state == EngineState::Failed {
            let final_line = format_telemetry_line(start.elapsed().as_secs(), &snap);
            println!("{final_line}");
            if let Some(ref err) = snap.last_error {
                println!("[熔断/失败详情] {}", redact_sensitive(err));
            }
            let _ = io::stdout().flush();
            failed = true;
            break;
        }

        if let Some(end) = deadline {
            if now >= end {
                let final_snap = supervisor.snapshot();
                println!(
                    "{}",
                    format_telemetry_line(start.elapsed().as_secs(), &final_snap)
                );
                let _ = io::stdout().flush();
                break;
            }
        }

        thread::sleep(Duration::from_millis(100));
    }

    supervisor.shutdown();

    if failed {
        println!("[aoqi-cli run] 引擎进入 Failed 状态，守护已安全清理并退出。");
        Ok(ExitCode::from(2))
    } else {
        println!("[aoqi-cli run] 运行结束，守护与子进程已安全回收。");
        Ok(ExitCode::SUCCESS)
    }
}

fn format_telemetry_line(elapsed_secs: u64, snap: &TelemetrySnapshot) -> String {
    let pid_text = snap
        .pid
        .map(|p| p.to_string())
        .unwrap_or_else(|| "-".to_owned());
    let peak_bytes = snap
        .memory
        .peak_private_bytes
        .max(snap.memory.peak_working_set_bytes);
    let safe_msg = redact_sensitive(&snap.last_message);
    format!(
        "[{}] state={:?}({}) | pid={} | private={} MB | ws={} MB | peak={} MB | uptime={} | restarts={}(win={}) | msg={}",
        format_duration_secs(elapsed_secs),
        snap.state,
        snap.state.label_zh(),
        pid_text,
        format_mb(snap.memory.private_bytes),
        format_mb(snap.memory.working_set_bytes),
        format_mb(peak_bytes),
        format_duration_secs(snap.uptime_secs),
        snap.total_restarts,
        snap.restarts_in_window,
        safe_msg
    )
}

// ---------------------------------------------------------------------------
// 8. aoqi-cli bench-lowspec
// ---------------------------------------------------------------------------

struct BenchRow {
    mode_name: String,
    preset: PerformancePreset,
    adapter_label: String,
    ticks: u64,
    rendered_frames: u64,
    skipped_renders: u64,
    avg_avm_ms: f64,
    avg_render_ms: Option<f64>,
    p95_render_ms: Option<f64>,
    private_mb: f64,
    working_set_mb: f64,
}

struct TempBenchDir(PathBuf);

impl Drop for TempBenchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cmd_bench_lowspec(root: Option<PathBuf>, seconds: u64) -> Result<ExitCode> {
    let paths = RuntimePaths::discover(root).context("无法解析运行根目录")?;
    let hw = HardwareProfile::detect();

    let total_secs = seconds.max(3);
    let per_mode_duration = Duration::from_secs((total_secs / 3).max(1));

    let bench_dir = paths
        .data_dir
        .join(format!("bench_lowspec_{}", std::process::id()));
    let _ = fs::remove_dir_all(&bench_dir);
    fs::create_dir_all(&bench_dir).context("创建基准测试临时目录失败")?;
    let _guard = TempBenchDir(bench_dir.clone());

    let swf_path = bench_dir.join("aoqi_bench_stage.swf");
    let swf_bytes = build_benchmark_swf_bytes()?;
    fs::write(&swf_path, &swf_bytes).context("写入合成基准 SWF 失败")?;
    let swf_url = Url::from_file_path(&swf_path)
        .map_err(|()| anyhow!("无法构造本地 SWF file:// URL"))?
        .to_string();
    let base_url = Url::from_directory_path(&bench_dir)
        .map_err(|()| anyhow!("无法构造本地基准目录 file:// URL"))?
        .to_string();

    println!("=========================================================================");
    println!(" 低配渲染与无头模式基准对比 (aoqi-cli bench-lowspec)");
    println!("=========================================================================");
    println!("  主机配置   : {}", hw.summary_zh());
    println!(
        "  测试负载   : 960x560 多矢量动画 SWF ({} bytes, 30 帧循环)",
        swf_bytes.len()
    );
    println!(
        "  每档时长   : {:.1} 秒 (总计约 {} 秒)",
        per_mode_duration.as_secs_f64(),
        total_secs
    );

    let mut rows = Vec::with_capacity(3);

    // Mode 1: HeadlessGrind 0-FPS (NullRenderer)
    rows.push(run_single_bench_mode(
        "HeadlessGrind 0-FPS",
        PerformancePreset::HeadlessGrind,
        false,
        &bench_dir.join("m1_headless"),
        &swf_url,
        &base_url,
        per_mode_duration,
    )?);
    let _ = aoqi_win32::trim_current_process_working_set();

    // Mode 2: Potato wgpu (Low / 0x MSAA / 20 FPS / LowPower)
    rows.push(run_single_bench_mode(
        "Potato wgpu",
        PerformancePreset::Potato,
        true,
        &bench_dir.join("m2_potato"),
        &swf_url,
        &base_url,
        per_mode_duration,
    )?);
    let _ = aoqi_win32::trim_current_process_working_set();

    // Mode 3: Balanced wgpu (Medium / 2x MSAA / 25 FPS)
    rows.push(run_single_bench_mode(
        "Balanced wgpu",
        PerformancePreset::Balanced,
        true,
        &bench_dir.join("m3_balanced"),
        &swf_url,
        &base_url,
        per_mode_duration,
    )?);

    println!();
    print!("{}", format_bench_table(&rows));
    Ok(ExitCode::SUCCESS)
}

// ---------------------------------------------------------------------------
// 9. aoqi-cli soak-stress (1080p60 + Memory Slope + Automation Soak Harness)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn cmd_soak_stress(
    root: Option<PathBuf>,
    seconds: u64,
    width: u32,
    height: u32,
    fps: u32,
    preset: PerformancePreset,
    backend_str: &str,
    force_low_power: bool,
    force_high_perf: bool,
    csv_path: Option<PathBuf>,
) -> Result<ExitCode> {
    let paths = RuntimePaths::discover(root).context("无法解析运行根目录")?;
    let soak_dir = paths.data_dir.join("soak_stress");
    let cache_dir = soak_dir.join("cache");
    let save_dir = soak_dir.join("save");
    fs::create_dir_all(&cache_dir)?;
    fs::create_dir_all(&save_dir)?;

    let swf_bytes = build_benchmark_swf_bytes()?;
    let swf_path = soak_dir.join("soak_1080p60.swf");
    fs::write(&swf_path, &swf_bytes).context("写入压测 SWF 失败")?;
    let swf_url = Url::from_file_path(&swf_path)
        .map_err(|_| anyhow!("无法生成压测 SWF file:// URL"))?
        .to_string();
    let base_url = Url::from_directory_path(&soak_dir)
        .map_err(|_| anyhow!("无法生成压测目录 URL"))?
        .to_string();

    let backend_pref = match backend_str.trim().to_ascii_lowercase().as_str() {
        "vulkan" | "vk" => GraphicsBackendPref::Vulkan,
        "dx12" | "d3d12" => GraphicsBackendPref::Dx12,
        "opengl" | "gl" => GraphicsBackendPref::OpenGl,
        "software" | "sw" | "warp" => GraphicsBackendPref::Software,
        _ => GraphicsBackendPref::Auto,
    };

    let mut settings = AppSettings::default();
    settings.apply_preset(preset);
    settings.performance.target_fps = fps;
    settings.performance.graphics_backend = backend_pref;
    if force_low_power {
        settings.performance.low_power_gpu = true;
    } else if force_high_perf {
        settings.performance.low_power_gpu = false;
    }
    settings.display.enhance = true;
    settings.display.frame_interp = 1;
    settings.display.muted = true;
    settings.performance.gc_interval_secs = 15;

    let cache = AssetCache::open(cache_dir.clone(), 64 * MB).context("打开压测缓存失败")?;
    let logger = Logger::in_memory();
    let bridge = AoqiHostBridge::with_urls(
        "http://aoqi.100bt.com/play/play.html",
        &base_url,
        cache.clone(),
        logger.clone(),
    );
    let packet_tap = PacketTap::new();
    let hub = aoqi_automation::AutomationHub::new(
        &soak_dir,
        soak_dir.join("replays"),
        logger.clone(),
    );
    hub.apply_settings(&settings);
    {
        let hub_tap = hub.clone();
        packet_tap.add_listener(move |pkt| {
            let _ = hub_tap.observe_packet(pkt);
        });
    }

    let mut cfg = EngineLaunchConfig::from_settings(&settings, save_dir, cache_dir, Vec::new());
    cfg.swf_url = swf_url;
    cfg.base_url = base_url;
    cfg.width = width.clamp(320, 3840);
    cfg.height = height.clamp(240, 2160);
    cfg.muted = true;

    let use_gpu = preset != PerformancePreset::HeadlessGrind && fps > 0;
    let (mut engine, descriptors_opt, adapter_label) = if use_gpu {
        let (descriptors, _surface, adapter_name, backend_name) = select_wgpu_descriptors(
            backend_pref,
            settings.performance.low_power_gpu,
            None,
        )
        .context("初始化 1080p60 wgpu 适配器失败")?;
        let engine = AoqiFlashEngine::new_with_wgpu(
            cfg,
            Arc::clone(&descriptors),
            bridge,
            packet_tap.clone(),
            cache,
            logger,
        )
        .context("创建 1080p60 wgpu 压测引擎失败")?;
        (engine, Some(descriptors), format!("{adapter_name} [{backend_name}]"))
    } else {
        let engine = AoqiFlashEngine::new_headless_probe(
            cfg,
            bridge,
            packet_tap.clone(),
            cache,
            logger,
        )
        .context("创建无头压测引擎失败")?;
        (engine, None, "None (Headless NullRenderer)".to_owned())
    };

    let duration_secs = seconds.max(5);
    let warmup_cut = (duration_secs as f64 * 0.2).clamp(3.0, 10.0);
    let target_fps = fps.max(1);
    let frame_period = Duration::from_nanos(1_000_000_000 / u64::from(target_fps));

    println!("============================================================");
    println!(" 奥奇传说本地合成场景压测 (aoqi-cli soak-stress)");
    println!("============================================================");
    println!(
        "  目标规格 : {}x{} @ {} FPS | 预设={} ({:?}) | CAS={} | 插帧={}",
        width,
        height,
        fps,
        preset.label_zh(),
        preset,
        settings.display.enhance,
        settings.display.frame_interp
    );
    println!(
        "  图形设备 : {} (low_power={})",
        adapter_label, settings.performance.low_power_gpu
    );
    println!("  持续时长 : {} 秒 (内存统计排除前 {warmup_cut:.1}s)", duration_secs);

    // Warm up SWF loading & shader compilation.
    for _ in 0..10 {
        let _ = engine.tick_and_render(16.67, false);
    }
    if let Some(ref desc) = descriptors_opt {
        let _ = desc.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(Duration::from_millis(200)),
        });
    }

    let mut csv_lines = vec![
        "sec,display_fps,swf_fps,avg_frame_ms,p95_frame_ms,private_mb,ws_mb,gpu_tex,gpu_tex_mb,gc_objs,packets"
            .to_owned(),
    ];

    let mut all_frame_ms: Vec<f64> = Vec::with_capacity((duration_secs as usize) * (target_fps as usize) + 64);
    let mut sec_frame_ms: Vec<f64> = Vec::with_capacity(128);
    let mut mem_samples: Vec<(f64, f64, f64)> = Vec::new(); // (elapsed_s, private_mb, ws_mb)
    let mut total_frames: u64 = 0;
    let mut total_daily_cycles: u64 = 0;
    let mut total_packets_fed: u64 = 0;

    let start = Instant::now();
    let mut next_frame_at = start;
    let mut last_tick = start;
    let mut last_sec_log = start;
    let mut sec_frames: u64 = 0;
    let initial_swf_frames = engine.low_spec_state().swf_rendered_frames;
    let mut sec_swf_before = initial_swf_frames;

    // Kick off continuous DailyEngine churn during the soak test to stress automation state machines.
    hub.start_daily(aoqi_protocol::DailyPresetConfig::default());

    let sample_xt_frames: [&[u8]; 4] = [
        b"%xt%TaskExtension%6_0%1%{\"tl\":[{\"id\":1,\"t\":101,\"s\":1}]}\0",
        b"%xt%TimelinessActExtension%1008_20170623_dt_0%1%{\"av\":125}\0",
        b"%xt%MailBoxExtension%62_2%1%{\"ml\":[{\"mid\":\"m1\",\"title\":\"daily\",\"read\":true}]}\0",
        b"%xt%ArenaExtension%16_24_A%1%{\"rank\":188,\"score\":2450,\"chances\":5}\0",
    ];

    while start.elapsed() < Duration::from_secs(duration_secs) {
        let now = Instant::now();
        let dt_ms = now.duration_since(last_tick).as_secs_f64() * 1000.0;
        last_tick = now;

        let t0 = Instant::now();
        let report = engine.tick_and_render(dt_ms.max(0.5), false);
        let frame_work_ms = t0.elapsed().as_secs_f64() * 1000.0;

        if report.rendered {
            total_frames += 1;
            sec_frames += 1;
        }
        all_frame_ms.push(frame_work_ms);
        sec_frame_ms.push(frame_work_ms);

        // Feed synthetic official Xt frames + drive DailyEngine to stress PacketTap & WorldStateStore.
        let frame_idx = (total_packets_fed as usize) % sample_xt_frames.len();
        packet_tap.feed_inbound(sample_xt_frames[frame_idx]);
        total_packets_fed += 1;
        if let Some((_item, _act)) = hub.next_daily_action() {
            hub.on_daily_action_result(true, "soak_ok");
        } else if !hub.daily_snapshot().active {
            total_daily_cycles += 1;
            hub.start_daily(aoqi_protocol::DailyPresetConfig::default());
        }

        // Sample telemetry once per second.
        let sec_elapsed = last_sec_log.elapsed();
        if sec_elapsed >= Duration::from_secs(1) {
            let elapsed_s = start.elapsed().as_secs_f64();
            let swf_now = engine.low_spec_state().swf_rendered_frames;
            let swf_delta = swf_now.saturating_sub(sec_swf_before);
            sec_swf_before = swf_now;

            let disp_fps = sec_frames as f64 / sec_elapsed.as_secs_f64();
            let swf_fps = swf_delta as f64 / sec_elapsed.as_secs_f64();
            let (avg_ms, p95_ms) = percentile_stats(&sec_frame_ms);
            let mem = aoqi_win32::sample_current_process().unwrap_or_default();
            let priv_mb = mem.private_bytes as f64 / MB as f64;
            let ws_mb = mem.working_set_bytes as f64 / MB as f64;
            let diag = engine.memory_diagnostics();

            mem_samples.push((elapsed_s, priv_mb, ws_mb));
            csv_lines.push(format!(
                "{:.1},{:.2},{:.2},{:.3},{:.3},{:.2},{:.2},{},{:.2},{},{}",
                elapsed_s,
                disp_fps,
                swf_fps,
                avg_ms,
                p95_ms,
                priv_mb,
                ws_mb,
                diag.live_textures,
                diag.live_texture_bytes as f64 / MB as f64,
                diag.gc_heap_bytes,
                total_packets_fed
            ));

            if mem_samples.len() == 1 || mem_samples.len() % 5 == 0 {
                println!(
                    "  [t={:4.0}s] Disp={:5.1} FPS | SWF={:4.1} FPS | Work Avg={:5.2}ms P95={:5.2}ms | Priv={:6.1} MB | WS={:6.1} MB | GPU Tex={} ({:.1}MB)",
                    elapsed_s,
                    disp_fps,
                    swf_fps,
                    avg_ms,
                    p95_ms,
                    priv_mb,
                    ws_mb,
                    diag.live_textures,
                    diag.live_texture_bytes as f64 / MB as f64,
                );
            }

            sec_frames = 0;
            sec_frame_ms.clear();
            last_sec_log = Instant::now();
        }

        // Precision drift-compensated 60 FPS pacing (hybrid sleep + short spin for sub-ms accuracy).
        next_frame_at += frame_period;
        let now_after = Instant::now();
        if next_frame_at > now_after {
            let wait = next_frame_at - now_after;
            if wait > Duration::from_millis(2) {
                thread::sleep(wait - Duration::from_millis(2));
            }
            while Instant::now() < next_frame_at {
                std::hint::spin_loop();
            }
        } else if now_after.duration_since(next_frame_at) > Duration::from_millis(50) {
            next_frame_at = now_after;
        }
    }

    let total_elapsed = start.elapsed().as_secs_f64().max(0.001);
    let achieved_fps = total_frames as f64 / total_elapsed;
    let total_swf_frames = engine.low_spec_state().swf_rendered_frames.saturating_sub(initial_swf_frames);
    let achieved_swf_fps = total_swf_frames as f64 / total_elapsed;
    let (avg_ms, p50_ms, p95_ms, p99_ms, max_ms) = full_percentile_stats(&all_frame_ms);

    // Exclude the initial warmup window from the short-term trend.
    let post_warmup: Vec<(f64, f64)> = mem_samples
        .iter()
        .filter(|(t, _, _)| *t >= warmup_cut)
        .map(|(t, p, _)| (*t, *p))
        .collect();
    let slope_mb_per_min = linear_regression_slope_per_min(&post_warmup);
    let enough_samples = post_warmup.len() >= 10 && post_warmup.iter().all(|(_, m)| *m > 0.0);
    let frame_budget_ms = 1000.0 / f64::from(target_fps);

    let start_priv = mem_samples.first().map(|x| x.1).unwrap_or(0.0);
    let warmup_priv = post_warmup.first().map(|x| x.1).unwrap_or(start_priv);
    let end_priv = mem_samples.last().map(|x| x.1).unwrap_or(0.0);
    let peak_priv = mem_samples
        .iter()
        .map(|x| x.1)
        .fold(0.0_f64, f64::max);
    let end_ws = mem_samples.last().map(|x| x.2).unwrap_or(0.0);
    let final_diag = engine.memory_diagnostics();
    let final_state = engine.low_spec_state();

    if let Some(ref csv) = csv_path {
        if let Some(parent) = csv.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        fs::write(csv, csv_lines.join("\n"))
            .with_context(|| format!("写入压测 CSV 失败: {}", csv.display()))?;
    }

    println!();
    println!("---------------- 本地合成 SWF 压测（无实服交互） ----------------");
    println!(
        "  引擎输出帧率 : {:.2} FPS (目标 {} FPS) | SWF 实际渲染: {:.2} FPS",
        achieved_fps, target_fps, achieved_swf_fps
    );
    println!(
        "  单帧工作耗时 : Avg={:.2}ms | P50={:.2}ms | P95={:.2}ms | P99={:.2}ms | Max={:.2}ms (目标预算={frame_budget_ms:.2}ms)",
        avg_ms, p50_ms, p95_ms, p99_ms, max_ms
    );
    println!(
        "  内存稳定性   : 初始={:.1} MB -> 预热={:.1} MB -> 结束={:.1} MB (峰值={:.1} MB, WS={:.1} MB)",
        start_priv, warmup_priv, end_priv, peak_priv, end_ws
    );
    println!(
        "  预热后内存   : {} ({} 个样本，仅供趋势参考)",
        if enough_samples { format!("{slope_mb_per_min:+.2} MB/min") } else { "有效样本不足".into() },
        post_warmup.len()
    );
    println!(
        "  GPU / GC 状态: 纹理={} ({:.1} MB) | 网格={} ({:.1} MB) | GC轮次={} | 回收网格={} 位图={}",
        final_diag.live_textures,
        final_diag.live_texture_bytes as f64 / MB as f64,
        final_diag.live_meshes,
        final_diag.live_mesh_bytes as f64 / MB as f64,
        final_state.gc_cycles,
        final_diag.evicted_shapes_total,
        final_diag.evicted_bitmaps_total
    );
    println!(
        "  离线模拟     : 注入={} 条 | 解码={} 条 | 模拟日常重启={} 次 | WorldTasks={}",
        total_packets_fed,
        packet_tap.stats().decoded_packets,
        total_daily_cycles,
        hub.world_snapshot().tasks.len()
    );
    if let Some(ref csv) = csv_path {
        println!("  CSV 导出     : {}", csv.display());
    }

    let fps_ok = !use_gpu || (total_swf_frames > 0 && achieved_fps >= (target_fps as f64) * 0.92);
    let mem_ok = enough_samples && slope_mb_per_min <= 2.0 && (end_priv - warmup_priv) <= 16.0;
    let latency_ok = p95_ms <= frame_budget_ms;

    println!(
        "  综合压测结论 : {}",
        if fps_ok && mem_ok && latency_ok {
            "PASS (本次合成场景在阈值内)"
        } else {
            "WARN (样本不足或指标超出阈值)"
        }
    );

    drop(engine);
    drop(descriptors_opt);

    if fps_ok && mem_ok && latency_ok {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::from(2))
    }
}

fn percentile_stats(samples: &[f64]) -> (f64, f64) {
    if samples.is_empty() {
        return (0.0, 0.0);
    }
    let mut s = samples.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let avg = s.iter().sum::<f64>() / s.len() as f64;
    let idx = (((s.len() as f64) * 0.95).ceil() as usize)
        .saturating_sub(1)
        .min(s.len() - 1);
    let p95 = s[idx];
    (avg, p95)
}

fn full_percentile_stats(samples: &[f64]) -> (f64, f64, f64, f64, f64) {
    if samples.is_empty() {
        return (0.0, 0.0, 0.0, 0.0, 0.0);
    }
    let mut s = samples.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let avg = s.iter().sum::<f64>() / s.len() as f64;
    let pick = |q: f64| -> f64 {
        let idx = ((s.len() as f64) * q).ceil() as usize;
        s[idx.saturating_sub(1).min(s.len() - 1)]
    };
    (avg, pick(0.50), pick(0.95), pick(0.99), *s.last().unwrap_or(&0.0))
}

fn linear_regression_slope_per_min(points: &[(f64, f64)]) -> f64 {
    if points.len() < 2 {
        return 0.0;
    }
    let n = points.len() as f64;
    let mean_x = points.iter().map(|(x, _)| *x).sum::<f64>() / n;
    let mean_y = points.iter().map(|(_, y)| *y).sum::<f64>() / n;
    let mut num = 0.0;
    let mut den = 0.0;
    for &(x, y) in points {
        let dx = x - mean_x;
        num += dx * (y - mean_y);
        den += dx * dx;
    }
    if den <= 1e-9 {
        0.0
    } else {
        (num / den) * 60.0
    }
}

fn run_single_bench_mode(
    mode_name: &str,
    preset: PerformancePreset,
    use_wgpu: bool,
    work_dir: &Path,
    swf_url: &str,
    base_url: &str,
    duration: Duration,
) -> Result<BenchRow> {
    let cache_dir = work_dir.join("cache");
    let save_dir = work_dir.join("save");
    fs::create_dir_all(&cache_dir)?;
    fs::create_dir_all(&save_dir)?;

    let mut settings = AppSettings::default();
    settings.apply_preset(preset);
    settings.display.muted = true;

    let cache = AssetCache::open(cache_dir.clone(), 32 * MB).context("打开基准缓存失败")?;
    let logger = Logger::in_memory();
    let bridge = AoqiHostBridge::with_urls(
        "http://aoqi.100bt.com/play/play.html",
        base_url,
        cache.clone(),
        logger.clone(),
    );
    let packet_tap = PacketTap::new();

    let mut cfg = EngineLaunchConfig::from_settings(&settings, save_dir, cache_dir, Vec::new());
    cfg.swf_url = swf_url.to_owned();
    cfg.base_url = base_url.to_owned();
    cfg.width = 960;
    cfg.height = 560;
    cfg.muted = true;

    let (mut engine, descriptors_opt, adapter_label) = if use_wgpu {
        let (descriptors, _surface, adapter_name, backend_name) =
            select_wgpu_descriptors(GraphicsBackendPref::Auto, settings.performance.low_power_gpu, None)
                .context("初始化 wgpu 离屏 StageTextureTarget 失败")?;
        let mut engine = AoqiFlashEngine::new_with_wgpu(
            cfg,
            Arc::clone(&descriptors),
            bridge,
            packet_tap,
            cache,
            logger,
        )
        .with_context(|| format!("创建 {mode_name} wgpu 引擎失败"))?;

        if engine.stage_texture_view().is_none() {
            bail!("{mode_name} 未成功创建离屏 StageTextureTarget");
        }
        (
            engine,
            Some(descriptors),
            format!("{adapter_name} [{backend_name}]"),
        )
    } else {
        let engine = AoqiFlashEngine::new_headless_probe(cfg, bridge, packet_tap, cache, logger)
            .with_context(|| format!("创建 {mode_name} 无头引擎失败"))?;
        (engine, None, "None (NullRenderer 0-FPS)".to_owned())
    };

    // Warm up async file load + initial shader/pipeline compilation.
    for _ in 0..8 {
        let _ = engine.tick_and_render(20.0, false);
    }
    if let Some(ref desc) = descriptors_opt {
        let _ = desc.device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
    }

    // Use a 20 ms virtual step (50 Hz) so Potato (20 FPS = 50 ms) and Balanced
    // (25 FPS = 40 ms) naturally produce both AVM-only ticks and AVM+Render ticks,
    // allowing clean separation of AVM2 tick latency vs GPU render latency.
    const STEP_DT_MS: f64 = 20.0;
    const MIN_TICKS: u64 = 30;

    let mut avm_only_samples_ms: Vec<f64> = Vec::new();
    let mut render_total_samples_ms: Vec<f64> = Vec::new();
    let mut ticks: u64 = 0;
    let mut rendered_frames: u64 = 0;
    let mut skipped_renders: u64 = 0;

    let start = Instant::now();
    while start.elapsed() < duration || ticks < MIN_TICKS {
        let t0 = Instant::now();
        let report = engine.tick_and_render(STEP_DT_MS, false);
        if report.rendered {
            if let Some(ref desc) = descriptors_opt {
                let _ = desc.device.poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: None,
                });
            }
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        ticks += 1;

        if report.rendered {
            rendered_frames += 1;
            render_total_samples_ms.push(elapsed_ms);
        } else {
            skipped_renders += 1;
            avm_only_samples_ms.push(elapsed_ms);
        }

        // Prevent runaway CPU spin on extremely fast machines while keeping accurate sample timing.
        if ticks >= 400 && start.elapsed() >= duration {
            break;
        }
        thread::yield_now();
    }

    let avg_avm_ms = if avm_only_samples_ms.is_empty() {
        0.0
    } else {
        avm_only_samples_ms.iter().sum::<f64>() / avm_only_samples_ms.len() as f64
    };

    let (avg_render_ms, p95_render_ms) = if render_total_samples_ms.is_empty() {
        (None, None)
    } else {
        let mut net_renders: Vec<f64> = render_total_samples_ms
            .iter()
            .map(|total| (total - avg_avm_ms).max(0.0))
            .collect();
        net_renders.sort_by(|a, b| a.total_cmp(b));
        let avg = net_renders.iter().sum::<f64>() / net_renders.len() as f64;
        let p95_idx = ((net_renders.len() as f64) * 0.95).ceil() as usize;
        let p95 = net_renders[p95_idx.saturating_sub(1).min(net_renders.len() - 1)];
        (Some(avg), Some(p95))
    };

    let (private_mb, working_set_mb) = match aoqi_win32::sample_current_process() {
        Ok(s) => (
            s.private_bytes as f64 / MB as f64,
            s.working_set_bytes as f64 / MB as f64,
        ),
        Err(_) => (0.0, 0.0),
    };

    // Explicitly drop engine & GPU descriptors before returning so next mode starts cleanly.
    drop(engine);
    drop(descriptors_opt);

    Ok(BenchRow {
        mode_name: mode_name.to_owned(),
        preset,
        adapter_label,
        ticks,
        rendered_frames,
        skipped_renders,
        avg_avm_ms,
        avg_render_ms,
        p95_render_ms,
        private_mb,
        working_set_mb,
    })
}

fn format_bench_table(rows: &[BenchRow]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{:<20} {:>7} {:>8} {:>9} {:>10} {:>10} {:>9} {:>9}\n",
        "模式", "Ticks", "渲染帧", "AVM(ms)", "渲染均(ms)", "渲染P95", "Priv(MB)", "WS(MB)"
    ));
    out.push_str(&"-".repeat(92));
    out.push('\n');

    for row in rows {
        let avg_render = row
            .avg_render_ms
            .map(|v| format!("{v:.3}"))
            .unwrap_or_else(|| "0.000(跳过)".to_owned());
        let p95_render = row
            .p95_render_ms
            .map(|v| format!("{v:.3}"))
            .unwrap_or_else(|| "-".to_owned());
        out.push_str(&format!(
            "{:<20} {:>7} {:>8} {:>9.3} {:>10} {:>10} {:>9.1} {:>9.1}\n",
            row.mode_name,
            row.ticks,
            row.rendered_frames,
            row.avg_avm_ms,
            avg_render,
            p95_render,
            row.private_mb,
            row.working_set_mb
        ));
    }

    out.push_str(&"-".repeat(92));
    out.push('\n');
    for row in rows {
        out.push_str(&format!(
            "  * {:<20} [{} | 跳过渲染 {} 帧] GPU: {}\n",
            row.mode_name,
            row.preset.label_zh(),
            row.skipped_renders,
            row.adapter_label
        ));
    }
    out
}

/// Builds a self-contained, deterministic 30-frame 960x560 animated vector SWF
/// with multiple filled geometric shapes so offscreen `wgpu` rendering exercises
/// real tessellation, transforms, and MSAA differences offline.
fn build_benchmark_swf_bytes() -> Result<Vec<u8>> {
    use ruffle_core::swf::{
        Color, Compression, FillStyle, Fixed8, Header, Matrix, PlaceObject, PlaceObjectAction,
        Point, PointDelta, Rectangle, Shape, ShapeFlag, ShapeRecord, ShapeStyles, StyleChangeData,
        Tag, Twips,
    };

    let make_rect_shape = |id: u16, w_px: f64, h_px: f64, color: Color| -> Shape {
        let w = Twips::from_pixels(w_px);
        let h = Twips::from_pixels(h_px);
        let bounds = Rectangle {
            x_min: Twips::ZERO,
            x_max: w,
            y_min: Twips::ZERO,
            y_max: h,
        };
        Shape {
            version: 4,
            id,
            shape_bounds: bounds.clone(),
            edge_bounds: bounds,
            flags: ShapeFlag::empty(),
            styles: ShapeStyles {
                fill_styles: vec![FillStyle::Color(color)],
                line_styles: Vec::new(),
            },
            shape: vec![
                ShapeRecord::StyleChange(Box::new(StyleChangeData {
                    move_to: Some(Point::ZERO),
                    fill_style_0: None,
                    fill_style_1: Some(1),
                    line_style: None,
                    new_styles: None,
                })),
                ShapeRecord::StraightEdge {
                    delta: PointDelta::new(w, Twips::ZERO),
                },
                ShapeRecord::CurvedEdge {
                    control_delta: PointDelta::new(Twips::from_pixels(18.0), h / 2),
                    anchor_delta: PointDelta::new(Twips::from_pixels(-18.0), h / 2),
                },
                ShapeRecord::StraightEdge {
                    delta: PointDelta::new(-w, Twips::ZERO),
                },
                ShapeRecord::StraightEdge {
                    delta: PointDelta::new(Twips::ZERO, -h),
                },
            ],
        }
    };

    let num_frames: u16 = 30;
    let header = Header {
        compression: Compression::None,
        version: 10,
        stage_size: Rectangle {
            x_min: Twips::ZERO,
            x_max: Twips::from_pixels(960.0),
            y_min: Twips::ZERO,
            y_max: Twips::from_pixels(560.0),
        },
        frame_rate: Fixed8::from_f32(25.0),
        num_frames,
    };

    let colors = [
        Color::from_rgb(0x38BDF8, 0xE8),
        Color::from_rgb(0xF472B6, 0xD8),
        Color::from_rgb(0x34D399, 0xD8),
        Color::from_rgb(0xFBBF24, 0xD8),
    ];

    let mut tags: Vec<Tag<'static>> = Vec::new();
    tags.push(Tag::SetBackgroundColor(Color::from_rgb(0x0F172A, 0xFF)));
    for (i, &color) in colors.iter().enumerate() {
        tags.push(Tag::DefineShape(Box::new(make_rect_shape(
            (i + 1) as u16,
            200.0 + (i as f64) * 28.0,
            120.0 + (i as f64) * 18.0,
            color,
        ))));
    }

    for frame in 0..num_frames {
        for i in 0..colors.len() {
            let id = (i + 1) as u16;
            let depth = (i + 1) as u16;
            let tx = 40.0 + ((frame as f64 * 19.0 + i as f64 * 130.0) % 680.0);
            let ty = 30.0 + ((frame as f64 * 11.0 + i as f64 * 95.0) % 360.0);
            let matrix = Matrix::translate(Twips::from_pixels(tx), Twips::from_pixels(ty));
            tags.push(Tag::PlaceObject(Box::new(PlaceObject {
                version: 2,
                action: if frame == 0 {
                    PlaceObjectAction::Place(id)
                } else {
                    PlaceObjectAction::Modify
                },
                depth,
                matrix: Some(matrix),
                color_transform: None,
                ratio: None,
                name: None,
                clip_depth: None,
                class_name: None,
                filters: None,
                background_color: None,
                blend_mode: None,
                clip_actions: None,
                has_image: false,
                is_bitmap_cached: None,
                is_visible: None,
                amf_data: None,
            })));
        }
        tags.push(Tag::ShowFrame);
    }

    let mut out = Vec::new();
    ruffle_core::swf::write_swf(&header, &tags, &mut out)
        .map_err(|e| anyhow!("生成基准 SWF 字节流失败: {e}"))?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// Shared formatting & sanitization helpers
// ---------------------------------------------------------------------------

/// Strips query strings, fragments, and credentials from any URL before display
/// so tokens/cookies/session IDs can NEVER appear in CLI output.
fn sanitize_url_for_display(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "(empty)".to_owned();
    }
    match Url::parse(trimmed) {
        Ok(parsed) => {
            let scheme = parsed.scheme();
            if scheme == "file" {
                let name = parsed
                    .path_segments()
                    .and_then(|mut s| s.next_back())
                    .unwrap_or("local.swf");
                return format!("file://.../{name}");
            }
            let host = parsed.host_str().unwrap_or("<no-host>");
            let port_part = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
            let path = redact_sensitive(parsed.path());
            let has_secret_parts = parsed.query().is_some() || parsed.fragment().is_some();
            if has_secret_parts {
                format!("{scheme}://{host}{port_part}{path} (query/fragment omitted)")
            } else {
                format!("{scheme}://{host}{port_part}{path}")
            }
        }
        Err(_) => "<unparseable-url redacted>".to_owned(),
    }
}

fn derive_base_url_for_swf(swf_url: &str, configured_base: &str) -> String {
    if let Ok(parsed) = Url::parse(swf_url) {
        if parsed.scheme() == "file" {
            if let Ok(mut dir_url) = Url::parse(swf_url) {
                if let Ok(mut segs) = dir_url.path_segments_mut() {
                    segs.pop();
                    segs.push("");
                }
                return dir_url.to_string();
            }
        } else if swf_url.starts_with(configured_base) {
            return configured_base.to_owned();
        } else if let Ok(base) = parsed.join("./") {
            return base.to_string();
        }
    }
    configured_base.to_owned()
}

fn format_with_commas(value: i64) -> String {
    let negative = value < 0;
    let digits = value.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if negative {
        out.push('-');
    }
    for (idx, ch) in digits.chars().enumerate() {
        if idx > 0 && (digits.len() - idx) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn truncate_display(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        let mut s: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use aoqi_protocol::{BattleTurnLine, MemorySample};

    #[test]
    fn cli_parses_all_subcommands_and_flags() {
        // 1. check
        let parsed = Cli::try_parse_from(["aoqi-cli", "check", "--root", r"E:\aoqi"]).unwrap();
        match parsed.command {
            Commands::Check { root } => assert_eq!(root, Some(PathBuf::from(r"E:\aoqi"))),
            other => panic!("unexpected command: {other:?}"),
        }

        // 2. hw-info
        let parsed = Cli::try_parse_from(["aoqi-cli", "hw-info"]).unwrap();
        assert!(matches!(parsed.command, Commands::HwInfo));

        // 3. probe-flash defaults & overrides
        let parsed = Cli::try_parse_from(["aoqi-cli", "probe-flash"]).unwrap();
        match parsed.command {
            Commands::ProbeFlash {
                root,
                seconds,
                url,
                preset,
                use_saved_session,
                account,
            } => {
                assert_eq!(root, None);
                assert_eq!(seconds, 15);
                assert_eq!(url, DEFAULT_SWF_URL);
                assert_eq!(preset, PresetArg::Balanced);
                assert!(!use_saved_session);
                assert_eq!(account, "default");
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let parsed = Cli::try_parse_from([
            "aoqi-cli",
            "probe-flash",
            "--root",
            "work",
            "--seconds",
            "8",
            "--url",
            "http://aoqi.100bt.com/play/custom.swf",
            "--preset",
            "headless",
            "--use-saved-session",
            "--account",
            "alt1",
        ])
        .unwrap();
        match parsed.command {
            Commands::ProbeFlash {
                root,
                seconds,
                url,
                preset,
                use_saved_session,
                account,
            } => {
                assert_eq!(root, Some(PathBuf::from("work")));
                assert_eq!(seconds, 8);
                assert_eq!(url, "http://aoqi.100bt.com/play/custom.swf");
                assert_eq!(PerformancePreset::from(preset), PerformancePreset::HeadlessGrind);
                assert!(use_saved_session);
                assert_eq!(account, "alt1");
            }
            other => panic!("unexpected command: {other:?}"),
        }

        // 3b. import-session
        let parsed = Cli::try_parse_from([
            "aoqi-cli",
            "import-session",
            "--account",
            "main",
            "--cookies-json",
            "cookies.json",
            "--shred",
        ])
        .unwrap();
        match parsed.command {
            Commands::ImportSession {
                root,
                account,
                cookies_json,
                shred,
            } => {
                assert_eq!(root, None);
                assert_eq!(account, "main");
                assert_eq!(cookies_json, PathBuf::from("cookies.json"));
                assert!(shred);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        // 4. probe-h5
        let parsed = Cli::try_parse_from(["aoqi-cli", "probe-h5", "--seconds", "20"]).unwrap();
        match parsed.command {
            Commands::ProbeH5 { root, seconds } => {
                assert_eq!(root, None);
                assert_eq!(seconds, 20);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        // 5. replay
        let parsed = Cli::try_parse_from(["aoqi-cli", "replay", "222.json", "--json"]).unwrap();
        match parsed.command {
            Commands::Replay { path, json } => {
                assert_eq!(path, PathBuf::from("222.json"));
                assert!(json);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        // 6. migrate
        let parsed = Cli::try_parse_from([
            "aoqi-cli",
            "migrate",
            "--root",
            "r",
            "--mypura",
            "settings.json",
            "--ini",
            "config.ini",
        ])
        .unwrap();
        match parsed.command {
            Commands::Migrate { root, mypura, ini } => {
                assert_eq!(root, Some(PathBuf::from("r")));
                assert_eq!(mypura, Some(PathBuf::from("settings.json")));
                assert_eq!(ini, Some(PathBuf::from("config.ini")));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        // 7. run
        let parsed = Cli::try_parse_from([
            "aoqi-cli",
            "run",
            "--backend",
            "mock",
            "--seconds",
            "12",
            "--soft-mb",
            "256",
            "--hard-mb",
            "512",
            "--max-restarts",
            "2",
            "--mock-args",
            "--leak-mb-per-sec 64 --exit-after 5",
        ])
        .unwrap();
        match parsed.command {
            Commands::Run {
                root,
                backend,
                seconds,
                soft_mb,
                hard_mb,
                max_restarts,
                mock_args,
            } => {
                assert_eq!(root, None);
                assert_eq!(backend.map(EngineBackendKind::from), Some(EngineBackendKind::Mock));
                assert_eq!(seconds, Some(12));
                assert_eq!(soft_mb, Some(256));
                assert_eq!(hard_mb, Some(512));
                assert_eq!(max_restarts, Some(2));
                assert_eq!(
                    mock_args.as_deref(),
                    Some("--leak-mb-per-sec 64 --exit-after 5")
                );
            }
            other => panic!("unexpected command: {other:?}"),
        }

        // 8. bench-lowspec
        let parsed =
            Cli::try_parse_from(["aoqi-cli", "bench-lowspec", "--seconds", "9"]).unwrap();
        match parsed.command {
            Commands::BenchLowspec { root, seconds } => {
                assert_eq!(root, None);
                assert_eq!(seconds, 9);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn preset_and_backend_enum_mappings_are_exact() {
        assert_eq!(PerformancePreset::from(PresetArg::Potato), PerformancePreset::Potato);
        assert_eq!(
            PerformancePreset::from(PresetArg::Balanced),
            PerformancePreset::Balanced
        );
        assert_eq!(
            PerformancePreset::from(PresetArg::High),
            PerformancePreset::HighQuality
        );
        assert_eq!(
            PerformancePreset::from(PresetArg::Headless),
            PerformancePreset::HeadlessGrind
        );

        assert_eq!(
            EngineBackendKind::from(BackendArg::Flash),
            EngineBackendKind::RustFlash
        );
        assert_eq!(
            EngineBackendKind::from(BackendArg::H5),
            EngineBackendKind::H5Fallback
        );
        assert_eq!(
            EngineBackendKind::from(BackendArg::Mock),
            EngineBackendKind::Mock
        );
    }

    #[test]
    fn replay_formatter_renders_chinese_summary_and_caps_turns_at_15() {
        let mut turns = Vec::new();
        for i in 0..20usize {
            turns.push(BattleTurnLine {
                round_index: i / 5,
                actor_side: (i % 2) as i32,
                actor_owner: if i % 2 == 0 {
                    "开心飞蛾".to_owned()
                } else {
                    "守关Boss".to_owned()
                },
                actor_id: Some(2500 + i as i64),
                skill_id: Some(206500 + i as i64),
                targets_hit: 2,
                total_damage: 123_456 * (i as i64 + 1),
                had_crit: i % 3 == 0,
                had_block: i % 4 == 0,
            });
        }

        let summary = BattleSummary {
            battle_id: 43_274_406_992,
            cmd: "1019_1_0".to_owned(),
            activity_id: Some(4807),
            player_a: "开心飞蛾".to_owned(),
            player_b: "守关Boss".to_owned(),
            rounds: 4,
            total_actions: 20,
            total_damage_dealt_a: 3_757_030,
            total_damage_dealt_b: 35_521_300,
            crit_hits: 7,
            block_hits: 5,
            win_flag: Some(0),
            victory_a: Some(true),
            survival_a: Some(aoqi_protocol::TeamSurvival { alive: 4, total: 5 }),
            survival_b: Some(aoqi_protocol::TeamSurvival { alive: 0, total: 1 }),
            buff_pool_count: 68,
            turn_log: turns,
        };

        let text = format_battle_summary_zh(&summary);
        assert!(text.contains("43274406992"));
        assert!(text.contains("4807"));
        assert!(text.contains("开心飞蛾"));
        assert!(text.contains("守关Boss"));
        assert!(text.contains("A 方胜利"));
        assert!(text.contains("4/5  VS  0/1"));
        assert!(text.contains("3,757,030"));
        assert!(text.contains("35,521,300"));
        assert!(text.contains("暴击 7 次"));
        assert!(text.contains("格挡 5 次"));
        assert!(text.contains("Buff 池 68 项"));
        assert!(text.contains("前 15 条行动明细 (共 20 条)"));
        assert!(text.contains("其余 5 条行动已省略"));
        assert!(text.contains("暴击/格挡"));
    }

    #[test]
    fn sanitize_url_strips_query_tokens_and_fragments() {
        let secret_url =
            "https://account.100bt.com/login/web?sid=SECRET_SID_999&btst_f_sessionstr=SESS_ABC#token=XYZ";
        let safe = sanitize_url_for_display(secret_url);
        assert!(safe.contains("https://account.100bt.com/login/web"));
        assert!(!safe.contains("SECRET_SID_999"));
        assert!(!safe.contains("SESS_ABC"));
        assert!(!safe.contains("XYZ"));
        assert!(safe.contains("query/fragment omitted"));

        assert_eq!(sanitize_url_for_display(""), "(empty)");
        assert_eq!(
            sanitize_url_for_display("http://aoqi.100bt.com/play/start~20260618.swf"),
            "http://aoqi.100bt.com/play/start~20260618.swf"
        );
    }

    #[test]
    fn telemetry_line_redacts_secrets_and_includes_required_fields() {
        let snap = TelemetrySnapshot {
            state: EngineState::Running,
            pid: Some(4242),
            memory: MemorySample {
                private_bytes: 256 * MB,
                working_set_bytes: 300 * MB,
                peak_private_bytes: 320 * MB,
                peak_working_set_bytes: 350 * MB,
            },
            uptime_secs: 65,
            total_restarts: 2,
            restarts_in_window: 1,
            last_message: "运行中 token=SECRET_123".to_owned(),
            ..Default::default()
        };

        let line = format_telemetry_line(65, &snap);
        assert!(line.contains("state=Running(运行中)"));
        assert!(line.contains("pid=4242"));
        assert!(line.contains("private=256.0 MB"));
        assert!(line.contains("ws=300.0 MB"));
        assert!(line.contains("peak=350.0 MB"));
        assert!(line.contains("uptime=01:05"));
        assert!(line.contains("restarts=2(win=1)"));
        assert!(!line.contains("SECRET_123"));
        assert!(line.contains("token=<redacted>"));
    }

    #[test]
    fn synthetic_benchmark_swf_builds_valid_uncompressed_swf() {
        let bytes = build_benchmark_swf_bytes().expect("build benchmark SWF");
        assert!(bytes.starts_with(b"FWS"));
        assert!(bytes.len() > 200);
    }

    #[test]
    fn bench_table_formats_headless_and_wgpu_rows_cleanly() {
        let rows = vec![
            BenchRow {
                mode_name: "HeadlessGrind 0-FPS".to_owned(),
                preset: PerformancePreset::HeadlessGrind,
                adapter_label: "None (NullRenderer 0-FPS)".to_owned(),
                ticks: 100,
                rendered_frames: 0,
                skipped_renders: 100,
                avg_avm_ms: 0.045,
                avg_render_ms: None,
                p95_render_ms: None,
                private_mb: 32.5,
                working_set_mb: 48.0,
            },
            BenchRow {
                mode_name: "Potato wgpu".to_owned(),
                preset: PerformancePreset::Potato,
                adapter_label: "Intel UHD [dx12]".to_owned(),
                ticks: 100,
                rendered_frames: 40,
                skipped_renders: 60,
                avg_avm_ms: 0.052,
                avg_render_ms: Some(1.234),
                p95_render_ms: Some(2.100),
                private_mb: 96.4,
                working_set_mb: 120.8,
            },
        ];

        let table = format_bench_table(&rows);
        assert!(table.contains("HeadlessGrind 0-FPS"));
        assert!(table.contains("0.000(跳过)"));
        assert!(table.contains("Potato wgpu"));
        assert!(table.contains("1.234"));
        assert!(table.contains("Intel UHD [dx12]"));
    }

    #[test]
    fn migrate_command_imports_ini_and_mypura_and_saves_settings_toml() {
        let dir = std::env::temp_dir().join(format!(
            "aoqi_cli_migrate_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let ini_path = dir.join("legacy.ini");
        fs::write(
            &ini_path,
            "[engine]\nkind=flash\nwidth=1280\nheight=720\ncookie=plaintext_secret=123\n[memory]\nsoft_limit_mb=900\nhard_limit_mb=1500\n",
        )
        .unwrap();

        let mypura_path = dir.join("mypura.json");
        fs::write(
            &mypura_path,
            r#"{"token":"DO_NOT_IMPORT","battle_mode":2,"speed":5,"quality":"low"}"#,
        )
        .unwrap();

        let code = cmd_migrate(Some(dir.clone()), Some(mypura_path), Some(ini_path)).unwrap();
        assert_eq!(code, ExitCode::SUCCESS);

        let saved_toml = fs::read_to_string(dir.join("settings.toml")).unwrap();
        assert!(!saved_toml.contains("DO_NOT_IMPORT"));
        assert!(!saved_toml.contains("plaintext_secret"));

        let paths = RuntimePaths::from_root(&dir);
        let (loaded, created) = AppSettings::load_or_create(&paths).unwrap();
        assert!(!created);
        assert_eq!(loaded.engine.width, 1280);
        assert_eq!(loaded.memory.soft_limit_mb, 900);
        assert_eq!(loaded.memory.hard_limit_mb, 1500);
        assert_eq!(loaded.performance.speed, 5);
        assert_eq!(loaded.game.battle_mode, aoqi_protocol::BattleMode::UltraFast);

        let _ = fs::remove_dir_all(&dir);
    }
}
