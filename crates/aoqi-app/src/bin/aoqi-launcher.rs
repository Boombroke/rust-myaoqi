#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Ultra-lightweight, zero-bloat Watchdog Supervisor & Multi-Instance Launcher
//! for the pure-Rust Aoqi Legend suite (`aoqi-launcher.exe`).

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use aoqi_config::{sanitize_account_id, AppSettings, RuntimePaths};
use aoqi_ipc::{generate_session_token, EngineEvent, IpcClient};
use aoqi_protocol::{EngineBackendKind, EngineState, PerformancePreset, TelemetrySnapshot};
use aoqi_supervisor::{LaunchSpec, Supervisor};
use aoqi_telemetry::{LogLevel, Logger, TelemetryHistory, LOG_FILE_NAME};
use clap::{Parser, ValueEnum};

const APP_TITLE: &str = "奥奇传说启动器";
const WATCH_POLL_INTERVAL: Duration = Duration::from_millis(250);
const STARTUP_WATCH_TIMEOUT: Duration = Duration::from_secs(15);
const IPC_INITIAL_CONNECT_DELAY: Duration = Duration::from_millis(1_200);
const IPC_RETRY_INTERVAL: Duration = Duration::from_secs(3);
const IPC_MAX_ATTEMPTS_PER_PID: u32 = 5;

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

/// CLI backend override flag (`--backend <flash|h5|mock>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliBackend {
    #[value(name = "flash", alias = "rust_flash", alias = "rust-flash")]
    Flash,
    #[value(name = "h5", alias = "h5_fallback", alias = "h5-fallback")]
    H5,
    #[value(name = "mock")]
    Mock,
}

impl From<CliBackend> for EngineBackendKind {
    fn from(value: CliBackend) -> Self {
        match value {
            CliBackend::Flash => EngineBackendKind::RustFlash,
            CliBackend::H5 => EngineBackendKind::H5Fallback,
            CliBackend::Mock => EngineBackendKind::Mock,
        }
    }
}

/// CLI performance preset override flag (`--preset <potato|balanced|high|headless>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliPreset {
    #[value(name = "potato")]
    Potato,
    #[value(name = "balanced")]
    Balanced,
    #[value(name = "high", alias = "high_quality", alias = "high-quality")]
    High,
    #[value(name = "headless", alias = "headless_grind", alias = "headless-grind")]
    Headless,
}

impl CliPreset {
    fn as_cli_arg(self) -> &'static str {
        match self {
            Self::Potato => "potato",
            Self::Balanced => "balanced",
            Self::High => "high",
            Self::Headless => "headless",
        }
    }

    fn to_protocol(self) -> PerformancePreset {
        match self {
            Self::Potato => PerformancePreset::Potato,
            Self::Balanced => PerformancePreset::Balanced,
            Self::High => PerformancePreset::HighQuality,
            Self::Headless => PerformancePreset::HeadlessGrind,
        }
    }
}

/// Command-line arguments accepted by `aoqi-launcher.exe`.
#[derive(Debug, Clone, Parser, PartialEq, Eq)]
#[command(
    name = "aoqi-launcher",
    version,
    about = "奥奇传说纯 Rust 轻量看门狗与多开启动器"
)]
struct CliArgs {
    /// 显式指定运行根目录（包含 settings.toml、logs/、data/）
    #[arg(long, value_name = "DIR")]
    root: Option<PathBuf>,

    /// 启动的账号档案 ID（默认使用 settings.toml 中的 active_account_id）
    #[arg(long, value_name = "ID")]
    account: Option<String>,

    /// 覆盖配置中的运行后端 (flash | h5 | mock)
    #[arg(long, value_enum, value_name = "flash|h5|mock")]
    backend: Option<CliBackend>,

    /// 覆盖性能预设并转发给 aoqi-client.exe (potato | balanced | high | headless)
    #[arg(long, value_enum, value_name = "potato|balanced|high|headless")]
    preset: Option<CliPreset>,

    /// 直接启动目标进程而不进入看门狗守护循环（用于快速测试）
    #[arg(long)]
    no_watch: bool,
}

fn main() -> ExitCode {
    aoqi_win32::set_process_dpi_aware();
    install_ctrl_handler();

    let cli = CliArgs::parse();
    run_launcher(cli)
}

fn run_launcher(cli: CliArgs) -> ExitCode {
    let paths = match RuntimePaths::discover(cli.root.clone()) {
        Ok(paths) => paths,
        Err(err) => {
            aoqi_win32::show_error(
                APP_TITLE,
                &format!("无法定位运行根目录：\n{err}"),
            );
            return ExitCode::FAILURE;
        }
    };

    if let Err(err) = paths.ensure_base_dirs() {
        aoqi_win32::show_error(
            APP_TITLE,
            &format!(
                "无法创建运行数据目录（{}）：\n{err}",
                paths.root.display()
            ),
        );
        return ExitCode::FAILURE;
    }

    let (mut settings, created) = match AppSettings::load_or_create(&paths) {
        Ok(pair) => pair,
        Err(err) => {
            aoqi_win32::show_error(
                APP_TITLE,
                &format!(
                    "加载或初始化配置文件失败（{}）：\n{err}",
                    paths.settings_file.display()
                ),
            );
            return ExitCode::FAILURE;
        }
    };

    let logger = match Logger::new(&paths.logs_dir, settings.log_max_mb) {
        Ok(logger) => logger,
        Err(err) => {
            let mem = Logger::in_memory();
            mem.log_src(
                LogLevel::Warn,
                "launcher",
                format!(
                    "初始化磁盘日志失败（{}）：{err}，已降级为内存日志",
                    paths.logs_dir.display()
                ),
            );
            mem
        }
    };

    let history = TelemetryHistory::new();
    if settings.memory_csv {
        if let Err(err) = history.enable_csv(&paths.logs_dir, settings.log_max_mb) {
            logger.log_src(
                LogLevel::Warn,
                "launcher",
                format!("启用 memory.csv 记录失败：{err}"),
            );
        }
    }

    let account_id = resolve_account_id(cli.account.as_deref(), &settings);
    let backend = resolve_backend(cli.backend, &settings);

    settings.engine.backend = backend;
    if let Some(preset) = cli.preset {
        settings.apply_preset(preset.to_protocol());
    }
    settings.normalize();

    logger.log_src(
        LogLevel::Info,
        "launcher",
        format!(
            "aoqi-launcher 启动：root={}，account={}，backend={:?}，preset={:?}，no_watch={}，newly_created_settings={}",
            paths.root.display(),
            account_id,
            backend,
            settings.performance.preset,
            cli.no_watch,
            created
        ),
    );
    for warning in &settings.warnings {
        logger.log_src(LogLevel::Warn, "launcher", warning);
    }

    // Generate a fresh 256-bit session token and allocate a free loopback port
    // for RustFlash/Mock supervision (if port allocation fails, run standalone).
    let (ipc_port, ipc_token) = if matches!(
        backend,
        EngineBackendKind::RustFlash | EngineBackendKind::Mock
    ) {
        let token = generate_session_token();
        match pick_free_loopback_port() {
            Some(port) => {
                logger.log_src(
                    LogLevel::Info,
                    "launcher",
                    format!("已分配本机 IPC 端口 127.0.0.1:{port}（256-bit 会话令牌已生成）"),
                );
                (Some(port), Some(token))
            }
            None => {
                logger.log_src(
                    LogLevel::Warn,
                    "launcher",
                    "无法预分配空闲回环端口，将以独立模式启动引擎（无 IPC）",
                );
                (None, None)
            }
        }
    } else {
        (None, None)
    };

    let exe_dir = current_exe_dir();
    let mut spec = build_launch_spec(
        backend,
        &settings,
        &paths,
        &account_id,
        cli.preset,
        ipc_port,
        ipc_token,
    );

    if let Err(err_msg) = resolve_and_validate_executable(&mut spec, exe_dir.as_deref(), &paths) {
        logger.log_src(LogLevel::Error, "launcher", &err_msg);
        aoqi_win32::show_error(APP_TITLE, &err_msg);
        return ExitCode::FAILURE;
    }

    if cli.no_watch {
        return run_direct_no_watch(&spec, &logger);
    }

    let mut supervisor = Supervisor::spawn(
        spec.clone(),
        settings,
        paths.clone(),
        logger.clone(),
        Some(history.clone()),
        true,
    );

    let outcome = watch_supervisor(&supervisor, &history, &logger, &spec);

    // Guarantee clean teardown so ZERO orphan child processes ever remain.
    supervisor.shutdown();

    match outcome {
        WatchOutcome::CleanExit => {
            logger.log_src(LogLevel::Info, "launcher", "看门狗已安全关闭，所有子进程已清理");
            ExitCode::SUCCESS
        }
        WatchOutcome::Failed(reason) => {
            logger.log_src(
                LogLevel::Error,
                "launcher",
                format!("看门狗检测到引擎异常并终止：{reason}"),
            );
            let log_path = paths.logs_dir.join(LOG_FILE_NAME);
            aoqi_win32::show_error(
                &format!("{APP_TITLE} - 运行异常"),
                &format!(
                    "{reason}\n\n详细日志位置：\n{}",
                    log_path.display()
                ),
            );
            ExitCode::FAILURE
        }
    }
}

/// Resolves the active account ID, preferring an explicit non-empty `--account`
/// flag and falling back to `settings.active_account_id`, always sanitized for
/// safe isolated profile directories.
fn resolve_account_id(cli_account: Option<&str>, settings: &AppSettings) -> String {
    let raw = cli_account
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(settings.active_account_id.as_str());
    sanitize_account_id(raw)
}

/// Resolves the engine backend, preferring `--backend` over `settings.engine.backend`.
fn resolve_backend(cli_backend: Option<CliBackend>, settings: &AppSettings) -> EngineBackendKind {
    cli_backend
        .map(EngineBackendKind::from)
        .unwrap_or(settings.engine.backend)
}

/// Allocates an ephemeral free loopback TCP port on `127.0.0.1` by binding port 0
/// and immediately releasing the listener so the child engine can bind it.
fn pick_free_loopback_port() -> Option<u16> {
    TcpListener::bind(("127.0.0.1", 0))
        .ok()
        .and_then(|listener| listener.local_addr().ok())
        .map(|addr| addr.port())
        .filter(|&port| port != 0)
}

fn current_exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

fn binary_filename(stem: &str) -> String {
    if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_owned()
    }
}

/// Locates a sibling binary next to `aoqi-launcher.exe` first, then falls back
/// to the path discovered by [`RuntimePaths`].
fn locate_sibling_or_fallback(
    stem: &str,
    exe_dir: Option<&Path>,
    fallback: PathBuf,
) -> Option<PathBuf> {
    let filename = binary_filename(stem);
    if let Some(dir) = exe_dir {
        let sibling = dir.join(&filename);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    if fallback.is_file() {
        return Some(fallback);
    }
    None
}

/// Constructs a [`LaunchSpec`] for the selected backend, applying IPC arguments
/// (or standalone mode if port is `None` / `0`) and forwarding `--preset` to
/// `aoqi-client.exe` when overridden on the CLI.
fn build_launch_spec(
    backend: EngineBackendKind,
    settings: &AppSettings,
    paths: &RuntimePaths,
    account_id: &str,
    preset_override: Option<CliPreset>,
    ipc_port: Option<u16>,
    ipc_token: Option<String>,
) -> LaunchSpec {
    let valid_ipc = match (ipc_port, ipc_token) {
        (Some(port), Some(token)) if port != 0 && !token.is_empty() => Some((port, token)),
        _ => None,
    };

    let mut spec = match backend {
        EngineBackendKind::RustFlash => match valid_ipc {
            Some((port, token)) => LaunchSpec::rust_flash(settings, paths, account_id, port, token),
            None => {
                let mut flash_settings = settings.clone();
                flash_settings.engine.backend = EngineBackendKind::RustFlash;
                LaunchSpec::from_settings(&flash_settings, paths, account_id, None, None)
            }
        },
        EngineBackendKind::H5Fallback => LaunchSpec::h5_fallback(settings, paths, account_id),
        EngineBackendKind::Mock => {
            let (port, token) = match valid_ipc {
                Some((p, t)) => (Some(p), Some(t)),
                None => (None, None),
            };
            LaunchSpec::mock(settings, paths, account_id, port, token)
        }
    };

    if backend == EngineBackendKind::RustFlash {
        if let Some(preset) = preset_override {
            apply_preset_arg(&mut spec.args, preset);
        }
    }

    spec
}

/// Replaces any prior `--preset` flag in `args` and appends the CLI override.
fn apply_preset_arg(args: &mut Vec<String>, preset: CliPreset) {
    let mut cleaned = Vec::with_capacity(args.len() + 2);
    let mut skip_next = false;
    for arg in args.drain(..) {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg == "--preset" {
            skip_next = true;
            continue;
        }
        if arg.starts_with("--preset=") {
            continue;
        }
        cleaned.push(arg);
    }
    cleaned.push("--preset".to_owned());
    cleaned.push(preset.as_cli_arg().to_owned());
    *args = cleaned;
}

/// Resolves and verifies the backend executable on disk before launching,
/// returning a clear Chinese diagnostic message if missing.
fn resolve_and_validate_executable(
    spec: &mut LaunchSpec,
    exe_dir: Option<&Path>,
    paths: &RuntimePaths,
) -> Result<(), String> {
    match spec.backend {
        EngineBackendKind::RustFlash => {
            let fallback = paths.client_exe_path();
            if let Some(found) = locate_sibling_or_fallback("aoqi-client", exe_dir, fallback.clone())
            {
                update_spec_executable(spec, found, &paths.root);
                Ok(())
            } else {
                let expected_sibling = exe_dir
                    .map(|d| d.join(binary_filename("aoqi-client")))
                    .unwrap_or_else(|| fallback.clone());
                Err(format!(
                    "未找到核心游戏引擎程序 aoqi-client.exe，无法启动 Rust Flash 后端。\n\n\
                     已检查路径：\n\
                     • 启动器同目录：{}\n\
                     • 运行目录：{}\n\n\
                     请确认套件文件完整，或使用 --backend h5 切换至官方 H5 备用客户端。",
                    expected_sibling.display(),
                    fallback.display()
                ))
            }
        }
        EngineBackendKind::H5Fallback => {
            if spec.executable.is_file() {
                Ok(())
            } else {
                Err(format!(
                    "未找到 H5 备用浏览器程序：\n{}\n\n\
                     请确认已安装 Microsoft Edge 或 Google Chrome，或在 settings.toml 的 [engine] 中设置正确的 browser_path。",
                    spec.executable.display()
                ))
            }
        }
        EngineBackendKind::Mock => {
            let fallback = paths.mock_engine_path();
            if let Some(found) =
                locate_sibling_or_fallback("aoqi-mock-engine", exe_dir, fallback.clone())
            {
                update_spec_executable(spec, found, &paths.root);
                Ok(())
            } else {
                let expected_sibling = exe_dir
                    .map(|d| d.join(binary_filename("aoqi-mock-engine")))
                    .unwrap_or_else(|| fallback.clone());
                Err(format!(
                    "未找到测试模拟引擎程序 aoqi-mock-engine.exe。\n\n\
                     已检查路径：\n\
                     • 启动器同目录：{}\n\
                     • 运行目录：{}",
                    expected_sibling.display(),
                    fallback.display()
                ))
            }
        }
    }
}

fn update_spec_executable(spec: &mut LaunchSpec, exe_path: PathBuf, fallback_root: &Path) {
    spec.working_dir = exe_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| fallback_root.to_path_buf());
    spec.executable = exe_path;
}

/// Launches the target process directly without the watchdog supervisor loop
/// (`--no-watch`), waiting for process exit and propagating exit status.
fn run_direct_no_watch(spec: &LaunchSpec, logger: &Logger) -> ExitCode {
    for dir in &spec.extra_dirs {
        if !dir.as_os_str().is_empty() {
            if let Err(err) = fs::create_dir_all(dir) {
                let msg = format!("创建运行目录失败 {}：{err}", dir.display());
                logger.log_src(LogLevel::Error, "launcher", &msg);
                aoqi_win32::show_error(APP_TITLE, &msg);
                return ExitCode::FAILURE;
            }
        }
    }
    if !spec.profile_dir.as_os_str().is_empty() {
        if let Err(err) = fs::create_dir_all(&spec.profile_dir) {
            let msg = format!("创建账号配置目录失败 {}：{err}", spec.profile_dir.display());
            logger.log_src(LogLevel::Error, "launcher", &msg);
            aoqi_win32::show_error(APP_TITLE, &msg);
            return ExitCode::FAILURE;
        }
    }

    logger.log_src(
        LogLevel::Info,
        "launcher",
        format!(
            "直接启动模式（--no-watch）：{} {}",
            spec.executable.display(),
            spec.sanitized_args().join(" ")
        ),
    );

    #[cfg(windows)]
    if spec.backend == EngineBackendKind::H5Fallback {
        match aoqi_win32::shell_execute_detached(
            spec.executable.as_os_str(),
            &spec.args,
            &spec.working_dir,
        ) {
            Ok(handle) => {
                let wait_res = aoqi_win32::handle_wait(handle);
                aoqi_win32::close_raw_handle(handle);
                return match wait_res {
                    Ok(0) => {
                        logger.log_src(LogLevel::Info, "launcher", "H5 客户端正常退出");
                        ExitCode::SUCCESS
                    }
                    Ok(code) => {
                        logger.log_src(
                            LogLevel::Error,
                            "launcher",
                            format!("H5 客户端异常退出，退出码 {code}"),
                        );
                        ExitCode::FAILURE
                    }
                    Err(err) => {
                        logger.log_src(
                            LogLevel::Error,
                            "launcher",
                            format!("等待 H5 客户端退出失败：{err}"),
                        );
                        ExitCode::FAILURE
                    }
                };
            }
            Err(err) => {
                let msg = format!("直接启动 H5 客户端失败：{err}");
                logger.log_src(LogLevel::Error, "launcher", &msg);
                aoqi_win32::show_error(APP_TITLE, &msg);
                return ExitCode::FAILURE;
            }
        }
    }

    match Command::new(&spec.executable)
        .args(&spec.args)
        .current_dir(&spec.working_dir)
        .status()
    {
        Ok(status) if status.success() => {
            logger.log_src(
                LogLevel::Info,
                "launcher",
                format!("{}已正常退出（--no-watch）", spec.backend_label_zh()),
            );
            ExitCode::SUCCESS
        }
        Ok(status) => {
            let code = status.code().unwrap_or(-1);
            logger.log_src(
                LogLevel::Error,
                "launcher",
                format!(
                    "{}异常退出（--no-watch），退出码 {code}",
                    spec.backend_label_zh()
                ),
            );
            ExitCode::FAILURE
        }
        Err(err) => {
            let msg = format!("直接启动{}失败：{err}", spec.backend_label_zh());
            logger.log_src(LogLevel::Error, "launcher", &msg);
            aoqi_win32::show_error(APP_TITLE, &msg);
            ExitCode::FAILURE
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WatchOutcome {
    CleanExit,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WatchAction {
    Continue,
    CleanExit,
    Failed(String),
}

/// Pure, deterministic state machine backing Smart Exit Detection.
#[derive(Debug, Default)]
struct WatchState {
    seen_active: bool,
    last_pid: Option<u32>,
}

impl WatchState {
    fn evaluate(
        &mut self,
        snap: &TelemetrySnapshot,
        history_has_entries: bool,
        shutdown_requested: bool,
    ) -> WatchAction {
        if shutdown_requested {
            return WatchAction::CleanExit;
        }

        match snap.state {
            EngineState::Starting | EngineState::Running | EngineState::Restarting => {
                self.seen_active = true;
                self.last_pid = snap.pid;
                WatchAction::Continue
            }
            EngineState::Stopped => {
                if self.seen_active || history_has_entries {
                    WatchAction::CleanExit
                } else {
                    WatchAction::Continue
                }
            }
            EngineState::Failed => {
                let reason = snap
                    .last_error
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| {
                        if snap.last_message.trim().is_empty() {
                            "引擎运行异常，未返回详细错误信息。".to_owned()
                        } else {
                            snap.last_message.clone()
                        }
                    });
                WatchAction::Failed(reason)
            }
        }
    }
}

/// Non-blocking IPC telemetry bridge that attaches to `aoqi-client.exe` when
/// it opens an authenticated `aoqi_ipc::IpcServer`, forwarding live FPS, GPU
/// info, cache stats, and engine logs into [`Supervisor`] and [`Logger`].
struct IpcTelemetryBridge {
    port: u16,
    token: String,
    client: Option<IpcClient>,
    pending_connect: Option<Receiver<Option<IpcClient>>>,
    tracked_pid: Option<u32>,
    attempts_for_pid: u32,
    next_attempt_at: Option<Instant>,
}

impl IpcTelemetryBridge {
    fn new(port: u16, token: String) -> Self {
        Self {
            port,
            token,
            client: None,
            pending_connect: None,
            tracked_pid: None,
            attempts_for_pid: 0,
            next_attempt_at: None,
        }
    }

    fn poll(&mut self, supervisor: &Supervisor, logger: &Logger, snap: &TelemetrySnapshot) {
        if snap.state != EngineState::Running {
            self.reset_connection();
            return;
        }

        let Some(pid) = snap.pid else {
            self.reset_connection();
            return;
        };

        if self.tracked_pid != Some(pid) {
            self.reset_connection();
            self.tracked_pid = Some(pid);
            self.attempts_for_pid = 0;
            self.next_attempt_at = Some(Instant::now() + IPC_INITIAL_CONNECT_DELAY);
        }

        // Collect a completed background connect attempt if one is in flight.
        if let Some(rx) = self.pending_connect.as_ref() {
            match rx.try_recv() {
                Ok(Some(client)) => {
                    self.pending_connect = None;
                    self.client = Some(client);
                    logger.log_src(
                        LogLevel::Info,
                        "launcher-ipc",
                        format!("已连接引擎 IPC 遥测通道（PID={pid}，端口 {}）", self.port),
                    );
                }
                Ok(None) | Err(TryRecvError::Disconnected) => {
                    self.pending_connect = None;
                    if self.attempts_for_pid < IPC_MAX_ATTEMPTS_PER_PID {
                        self.next_attempt_at = Some(Instant::now() + IPC_RETRY_INTERVAL);
                    }
                }
                Err(TryRecvError::Empty) => {}
            }
        }

        // Launch a background connect attempt when ready and not yet connected.
        if self.client.is_none()
            && self.pending_connect.is_none()
            && self.attempts_for_pid < IPC_MAX_ATTEMPTS_PER_PID
            && self
                .next_attempt_at
                .map(|t| Instant::now() >= t)
                .unwrap_or(false)
        {
            self.attempts_for_pid += 1;
            self.next_attempt_at = None;
            let port = self.port;
            let token = self.token.clone();
            let (tx, rx) = mpsc::channel();
            if thread::Builder::new()
                .name("aoqi-launcher-ipc-probe".to_owned())
                .spawn(move || {
                    let connected = IpcClient::connect(port, &token, "launcher").ok();
                    let _ = tx.send(connected);
                })
                .is_ok()
            {
                self.pending_connect = Some(rx);
            }
        }

        // Drain incoming engine events without blocking the 250ms watchdog tick.
        let mut disconnected = false;
        if let Some(client) = self.client.as_ref() {
            while let Some(event) = client.try_recv_event() {
                match event {
                    EngineEvent::Ready {
                        gpu_adapter,
                        gpu_backend,
                        swf_url,
                    } => {
                        logger.log_src(
                            LogLevel::Info,
                            "launcher-ipc",
                            format!("引擎就绪：GPU={gpu_adapter} ({gpu_backend})，SWF={swf_url}"),
                        );
                        let cur = supervisor.snapshot();
                        supervisor.merge_engine_telemetry(
                            cur.fps,
                            cur.target_fps,
                            cur.speed_multiplier,
                            cur.headless_render_paused,
                            (!gpu_adapter.is_empty()).then_some(gpu_adapter),
                            (!gpu_backend.is_empty()).then_some(gpu_backend),
                            cur.cache_hits,
                            cur.cache_misses,
                            cur.cache_bytes,
                        );
                    }
                    EngineEvent::Telemetry(t) => {
                        supervisor.merge_engine_telemetry(
                            t.fps,
                            t.target_fps,
                            t.speed_multiplier,
                            t.headless_render_paused,
                            (!t.gpu_adapter_name.is_empty()).then_some(t.gpu_adapter_name),
                            (!t.gpu_backend.is_empty()).then_some(t.gpu_backend),
                            t.cache_hits,
                            t.cache_misses,
                            t.cache_bytes,
                        );
                    }
                    EngineEvent::Log { level, message } => {
                        logger.log_src(LogLevel::parse(&level), "engine", &message);
                    }
                    _ => {}
                }
            }
            if !client.is_connected() {
                disconnected = true;
            }
        }

        if disconnected {
            self.client = None;
            if self.attempts_for_pid < IPC_MAX_ATTEMPTS_PER_PID {
                self.next_attempt_at = Some(Instant::now() + IPC_RETRY_INTERVAL);
            }
        }
    }

    fn reset_connection(&mut self) {
        self.client = None;
        self.pending_connect = None;
        self.tracked_pid = None;
        self.next_attempt_at = None;
    }
}

/// Polls the [`Supervisor`] snapshot every 250ms with Smart Exit Detection:
/// - Clean user exit (`EngineState::Stopped` after launch) -> clean launcher shutdown.
/// - Crash or restart circuit-breaker trip (`EngineState::Failed`) -> report error & exit.
/// - Auto-restarts (`EngineState::Restarting` -> `Starting` -> `Running`) -> stay supervising.
fn watch_supervisor(
    supervisor: &Supervisor,
    history: &TelemetryHistory,
    logger: &Logger,
    spec: &LaunchSpec,
) -> WatchOutcome {
    let mut ipc_bridge = if spec.backend == EngineBackendKind::RustFlash {
        match (spec.ipc_port, spec.ipc_token.as_ref()) {
            (Some(port), Some(token)) if port != 0 && !token.is_empty() => {
                Some(IpcTelemetryBridge::new(port, token.clone()))
            }
            _ => None,
        }
    } else {
        None
    };

    let mut state = WatchState::default();
    let started_watch = Instant::now();

    loop {
        let snap = supervisor.snapshot();
        let history_has_entries = !history.is_empty();
        let shutdown_requested = SHUTDOWN_REQUESTED.load(Ordering::Acquire);

        match state.evaluate(&snap, history_has_entries, shutdown_requested) {
            WatchAction::CleanExit => {
                if shutdown_requested {
                    logger.log_src(LogLevel::Info, "launcher", "收到外部关闭信号，正在停止引擎");
                } else {
                    logger.log_src(
                        LogLevel::Info,
                        "launcher",
                        format!("{}已正常退出，看门狗结束运行", spec.backend_label_zh()),
                    );
                }
                return WatchOutcome::CleanExit;
            }
            WatchAction::Failed(reason) => {
                return WatchOutcome::Failed(reason);
            }
            WatchAction::Continue => {
                if !state.seen_active
                    && !history_has_entries
                    && started_watch.elapsed() >= STARTUP_WATCH_TIMEOUT
                {
                    return WatchOutcome::Failed(format!(
                        "等待{}启动超时（超过 {} 秒仍未进入运行状态）",
                        spec.backend_label_zh(),
                        STARTUP_WATCH_TIMEOUT.as_secs()
                    ));
                }
            }
        }

        if let Some(bridge) = ipc_bridge.as_mut() {
            bridge.poll(supervisor, logger, &snap);
        }

        thread::sleep(WATCH_POLL_INTERVAL);
    }
}

#[cfg(windows)]
fn install_ctrl_handler() {
    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleCtrlHandler(
            handler_routine: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }

    unsafe extern "system" fn handler(_ctrl_type: u32) -> i32 {
        SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
        1
    }

    unsafe {
        let _ = SetConsoleCtrlHandler(Some(handler), 1);
    }
}

#[cfg(not(windows))]
fn install_ctrl_handler() {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_test_dir(tag: &str) -> PathBuf {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "aoqi_launcher_test_{tag}_{}_{}",
            std::process::id(),
            seq
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn cli_parses_defaults_without_flags() {
        let cli = CliArgs::try_parse_from(["aoqi-launcher"]).expect("parse default args");
        assert_eq!(cli.root, None);
        assert_eq!(cli.account, None);
        assert_eq!(cli.backend, None);
        assert_eq!(cli.preset, None);
        assert!(!cli.no_watch);
    }

    #[test]
    fn cli_parses_all_flags_and_variants() {
        let cli = CliArgs::try_parse_from([
            "aoqi-launcher",
            "--root",
            r"E:\aoqi-custom",
            "--account",
            "alt_01",
            "--backend",
            "flash",
            "--preset",
            "potato",
            "--no-watch",
        ])
        .expect("parse full flags");

        assert_eq!(cli.root, Some(PathBuf::from(r"E:\aoqi-custom")));
        assert_eq!(cli.account.as_deref(), Some("alt_01"));
        assert_eq!(cli.backend, Some(CliBackend::Flash));
        assert_eq!(cli.preset, Some(CliPreset::Potato));
        assert!(cli.no_watch);

        for (raw, expected) in [
            ("flash", CliBackend::Flash),
            ("rust-flash", CliBackend::Flash),
            ("h5", CliBackend::H5),
            ("h5-fallback", CliBackend::H5),
            ("mock", CliBackend::Mock),
        ] {
            let parsed = CliArgs::try_parse_from(["aoqi-launcher", "--backend", raw])
                .expect("parse backend variant");
            assert_eq!(parsed.backend, Some(expected));
        }

        for (raw, expected, protocol) in [
            ("potato", CliPreset::Potato, PerformancePreset::Potato),
            ("balanced", CliPreset::Balanced, PerformancePreset::Balanced),
            ("high", CliPreset::High, PerformancePreset::HighQuality),
            ("headless", CliPreset::Headless, PerformancePreset::HeadlessGrind),
        ] {
            let parsed = CliArgs::try_parse_from(["aoqi-launcher", "--preset", raw])
                .expect("parse preset variant");
            assert_eq!(parsed.preset, Some(expected));
            assert_eq!(expected.to_protocol(), protocol);
        }
    }

    #[test]
    fn cli_rejects_invalid_backend_and_preset() {
        assert!(CliArgs::try_parse_from(["aoqi-launcher", "--backend", "invalid"]).is_err());
        assert!(CliArgs::try_parse_from(["aoqi-launcher", "--preset", "ultra"]).is_err());
    }

    #[test]
    fn backend_resolution_respects_cli_override_and_settings_fallback() {
        let mut settings = AppSettings::default();
        settings.engine.backend = EngineBackendKind::RustFlash;

        assert_eq!(resolve_backend(None, &settings), EngineBackendKind::RustFlash);
        assert_eq!(
            resolve_backend(Some(CliBackend::H5), &settings),
            EngineBackendKind::H5Fallback
        );
        assert_eq!(
            resolve_backend(Some(CliBackend::Mock), &settings),
            EngineBackendKind::Mock
        );

        settings.engine.backend = EngineBackendKind::H5Fallback;
        assert_eq!(
            resolve_backend(None, &settings),
            EngineBackendKind::H5Fallback
        );
        assert_eq!(
            resolve_backend(Some(CliBackend::Flash), &settings),
            EngineBackendKind::RustFlash
        );
    }

    #[test]
    fn account_resolution_uses_override_or_active_account_and_sanitizes() {
        let mut settings = AppSettings::default();
        settings.active_account_id = "main_acc".to_owned();

        assert_eq!(resolve_account_id(None, &settings), "main_acc");
        assert_eq!(resolve_account_id(Some("   "), &settings), "main_acc");
        assert_eq!(resolve_account_id(Some("alt 02"), &settings), "alt_02");
        assert_eq!(resolve_account_id(Some("..."), &settings), "default");
    }

    #[test]
    fn build_launch_spec_rust_flash_forwards_ipc_and_preset_override() {
        let paths = RuntimePaths::from_root(r"E:\aoqi-test-root");
        let mut settings = AppSettings::default();
        settings.engine.extra_args = "--preset balanced --fps 30".to_owned();

        let token = generate_session_token();
        assert_eq!(token.len(), 64);

        let spec = build_launch_spec(
            EngineBackendKind::RustFlash,
            &settings,
            &paths,
            "alt_1",
            Some(CliPreset::Headless),
            Some(24_567),
            Some(token.clone()),
        );

        assert_eq!(spec.backend, EngineBackendKind::RustFlash);
        assert_eq!(spec.account_id, "alt_1");
        assert!(spec.use_job_object);
        assert_eq!(spec.ipc_port, Some(24_567));
        assert_eq!(spec.ipc_token.as_deref(), Some(token.as_str()));

        // Duplicate --preset from extra_args was replaced cleanly by --preset headless.
        let preset_positions: Vec<usize> = spec
            .args
            .iter()
            .enumerate()
            .filter_map(|(i, a)| (a == "--preset").then_some(i))
            .collect();
        assert_eq!(preset_positions.len(), 1);
        assert_eq!(spec.args[preset_positions[0] + 1], "headless");
        assert!(spec.args.contains(&"--fps".to_owned()));
        assert!(spec.args.contains(&"30".to_owned()));
        assert!(!spec.sanitized_args().join(" ").contains(&token));
    }

    #[test]
    fn build_launch_spec_standalone_when_ipc_port_is_zero_or_none() {
        let paths = RuntimePaths::from_root(r"E:\aoqi-test-root");
        let settings = AppSettings::default();

        for port in [None, Some(0)] {
            let spec = build_launch_spec(
                EngineBackendKind::RustFlash,
                &settings,
                &paths,
                "default",
                None,
                port,
                Some(generate_session_token()),
            );
            assert_eq!(spec.ipc_port, None);
            assert_eq!(spec.ipc_token, None);
            assert!(!spec.args.contains(&"--ipc-port".to_owned()));
            assert!(!spec.args.contains(&"--ipc-token".to_owned()));
            assert!(spec.use_job_object);
        }
    }

    #[test]
    fn build_launch_spec_h5_and_mock_modes() {
        let paths = RuntimePaths::from_root(r"E:\aoqi-test-root");
        let settings = AppSettings::default();

        let h5_spec = build_launch_spec(
            EngineBackendKind::H5Fallback,
            &settings,
            &paths,
            "alt_h5",
            Some(CliPreset::Potato),
            Some(19_999),
            Some(generate_session_token()),
        );
        assert_eq!(h5_spec.backend, EngineBackendKind::H5Fallback);
        assert!(!h5_spec.use_job_object);
        assert_eq!(h5_spec.ipc_port, None);
        assert!(!h5_spec.args.contains(&"--preset".to_owned()));
        assert_eq!(
            h5_spec.profile_dir,
            paths.account_profile_dir("alt_h5").join("h5_profile")
        );

        let mock_spec = build_launch_spec(
            EngineBackendKind::Mock,
            &settings,
            &paths,
            "qa_slot",
            Some(CliPreset::High),
            Some(21_000),
            Some("tok_mock_123".to_owned()),
        );
        assert_eq!(mock_spec.backend, EngineBackendKind::Mock);
        assert!(mock_spec.use_job_object);
        assert_eq!(mock_spec.ipc_port, Some(21_000));
        assert!(mock_spec.args.contains(&"--ipc-port".to_owned()));
        assert!(!mock_spec.args.contains(&"--preset".to_owned()));
    }

    #[test]
    fn locate_sibling_or_fallback_prefers_exe_sibling_then_root() {
        let dir = temp_test_dir("locate_bin");
        let sibling_dir = dir.join("bin");
        let root_dir = dir.join("root");
        fs::create_dir_all(&sibling_dir).unwrap();
        fs::create_dir_all(&root_dir).unwrap();

        let fname = binary_filename("aoqi-client");
        let root_bin = root_dir.join(&fname);
        let sibling_bin = sibling_dir.join(&fname);

        // Neither exists yet.
        assert_eq!(
            locate_sibling_or_fallback("aoqi-client", Some(&sibling_dir), root_bin.clone()),
            None
        );

        // Only fallback in root exists.
        fs::write(&root_bin, b"stub").unwrap();
        assert_eq!(
            locate_sibling_or_fallback("aoqi-client", Some(&sibling_dir), root_bin.clone()),
            Some(root_bin.clone())
        );

        // Sibling next to launcher exe takes priority.
        fs::write(&sibling_bin, b"stub2").unwrap();
        assert_eq!(
            locate_sibling_or_fallback("aoqi-client", Some(&sibling_dir), root_bin),
            Some(sibling_bin)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_and_validate_executable_reports_missing_client_in_chinese_and_accepts_present() {
        let dir = temp_test_dir("validate_exe");
        let exe_dir = dir.join("exe_dir");
        let root_dir = dir.join("root_dir");
        fs::create_dir_all(&exe_dir).unwrap();
        fs::create_dir_all(&root_dir).unwrap();

        let paths = RuntimePaths::from_root(&root_dir);
        let settings = AppSettings::default();
        let mut spec = build_launch_spec(
            EngineBackendKind::RustFlash,
            &settings,
            &paths,
            "default",
            Some(CliPreset::Balanced),
            Some(19_888),
            Some(generate_session_token()),
        );

        // Missing aoqi-client.exe -> clear Chinese error message.
        let err = resolve_and_validate_executable(&mut spec, Some(&exe_dir), &paths)
            .expect_err("missing aoqi-client.exe must fail validation");
        assert!(err.contains("aoqi-client.exe"));
        assert!(err.contains("未找到"));

        // Present next to launcher exe -> succeeds and updates executable + working_dir.
        let sibling_client = exe_dir.join(binary_filename("aoqi-client"));
        fs::write(&sibling_client, b"stub").unwrap();
        resolve_and_validate_executable(&mut spec, Some(&exe_dir), &paths)
            .expect("present sibling aoqi-client.exe must pass validation");
        assert_eq!(spec.executable, sibling_client);
        assert_eq!(spec.working_dir, exe_dir);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_preset_arg_replaces_both_equals_and_split_forms() {
        let mut args = vec![
            "--account".to_owned(),
            "acc1".to_owned(),
            "--preset=high".to_owned(),
            "--fps".to_owned(),
            "30".to_owned(),
        ];
        apply_preset_arg(&mut args, CliPreset::Potato);
        assert_eq!(
            args,
            vec!["--account", "acc1", "--fps", "30", "--preset", "potato"]
        );
    }

    #[test]
    fn pick_free_loopback_port_returns_bindable_nonzero_port() {
        let port = pick_free_loopback_port().expect("should find free loopback port");
        assert!(port > 0);
        let listener =
            TcpListener::bind(("127.0.0.1", port)).expect("allocated port should be bindable");
        assert_eq!(listener.local_addr().unwrap().port(), port);
    }

    #[test]
    fn smart_exit_detection_handles_startup_restart_clean_exit_and_failure() {
        let mut ws = WatchState::default();

        // Initial Stopped before Supervisor's first launch tick -> Continue.
        let initial = TelemetrySnapshot {
            state: EngineState::Stopped,
            last_message: "等待启动".to_owned(),
            ..TelemetrySnapshot::default()
        };
        assert_eq!(ws.evaluate(&initial, false, false), WatchAction::Continue);

        // Transition to Starting -> Running -> Restarting -> Running -> Continue.
        let running = TelemetrySnapshot {
            state: EngineState::Running,
            pid: Some(1234),
            ..TelemetrySnapshot::default()
        };
        assert_eq!(ws.evaluate(&running, true, false), WatchAction::Continue);
        assert!(ws.seen_active);

        let restarting = TelemetrySnapshot {
            state: EngineState::Restarting,
            pid: None,
            ..TelemetrySnapshot::default()
        };
        assert_eq!(ws.evaluate(&restarting, true, false), WatchAction::Continue);

        // User closes window cleanly (exit code 0 -> Stopped) -> CleanExit.
        let stopped = TelemetrySnapshot {
            state: EngineState::Stopped,
            pid: None,
            last_message: "引擎已退出".to_owned(),
            ..TelemetrySnapshot::default()
        };
        assert_eq!(ws.evaluate(&stopped, true, false), WatchAction::CleanExit);

        // Ultra-fast clean exit before first poll saw Running, caught by history_has_entries.
        let mut fast_ws = WatchState::default();
        assert_eq!(
            fast_ws.evaluate(&stopped, true, false),
            WatchAction::CleanExit
        );

        // Crash or circuit-breaker trip -> Failed with error text.
        let failed = TelemetrySnapshot {
            state: EngineState::Failed,
            last_error: Some("Rust Flash 引擎异常退出，退出码 42".to_owned()),
            ..TelemetrySnapshot::default()
        };
        assert_eq!(
            ws.evaluate(&failed, true, false),
            WatchAction::Failed("Rust Flash 引擎异常退出，退出码 42".to_owned())
        );

        // External Ctrl+C shutdown signal -> CleanExit.
        assert_eq!(ws.evaluate(&running, true, true), WatchAction::CleanExit);
    }

    #[cfg(windows)]
    #[test]
    fn watchdog_exits_cleanly_on_zero_exit_and_reports_nonzero_failure() {
        let dir = temp_test_dir("watch_e2e");
        let paths = RuntimePaths::from_root(&dir);
        let cmd_exe = std::env::var_os("ComSpec")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe"));

        let mut settings = AppSettings::default();
        settings.memory_csv = false;

        // 1. Clean exit (code 0) -> WatchOutcome::CleanExit.
        let clean_spec = LaunchSpec::custom(
            EngineBackendKind::Mock,
            "clean_acc",
            cmd_exe.clone(),
            vec!["/C".to_owned(), "exit 0".to_owned()],
            dir.clone(),
            paths.account_profile_dir("clean_acc"),
        );
        let logger = Logger::in_memory();
        let history = TelemetryHistory::new();
        let mut sup = Supervisor::spawn(
            clean_spec.clone(),
            settings.clone(),
            paths.clone(),
            logger.clone(),
            Some(history.clone()),
            true,
        );
        let outcome = watch_supervisor(&sup, &history, &logger, &clean_spec);
        sup.shutdown();
        assert_eq!(outcome, WatchOutcome::CleanExit);

        // 2. Non-zero exit (code 7) -> WatchOutcome::Failed.
        let fail_spec = LaunchSpec::custom(
            EngineBackendKind::Mock,
            "fail_acc",
            cmd_exe,
            vec!["/C".to_owned(), "exit 7".to_owned()],
            dir.clone(),
            paths.account_profile_dir("fail_acc"),
        );
        let fail_history = TelemetryHistory::new();
        let mut fail_sup = Supervisor::spawn(
            fail_spec.clone(),
            settings,
            paths,
            logger.clone(),
            Some(fail_history.clone()),
            true,
        );
        let fail_outcome = watch_supervisor(&fail_sup, &fail_history, &logger, &fail_spec);
        fail_sup.shutdown();
        match fail_outcome {
            WatchOutcome::Failed(msg) => {
                assert!(
                    msg.contains('7'),
                    "expected exit code 7 in failure message, got: {msg}"
                );
            }
            other => panic!("expected WatchOutcome::Failed, got {other:?}"),
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
