//! Process lifecycle, memory-guard, hang-detection, and telemetry supervisor
//! supporting `RustFlash`, `H5Fallback`, and `Mock` engine backends.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as ProcessCommand, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use aoqi_config::{detect_default_browser_path, sanitize_account_id, AppSettings, RuntimePaths};
use aoqi_protocol::{EngineBackendKind, EngineState, MemorySample, TelemetrySnapshot};
use aoqi_telemetry::{redact_sensitive, unix_millis, LogLevel, Logger, TelemetryHistory};
use aoqi_win32::{JobObject, Responsiveness};

use crate::guard::{
    GuardAction, HangAction, HangDetector, MemoryGuard, RestartCircuitBreaker,
    HANG_SAMPLES_TO_RESTART,
};

const MB: u64 = 1024 * 1024;
const LOOP_SLICE: Duration = Duration::from_millis(40);
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(20);
const MIN_HANG_GRACE_MS: u64 = 10_000;
const H5_FIRST_SAMPLE_DELAY: Duration = Duration::from_secs(8);

/// CLI flags whose immediately following argument (or `=value` suffix) contains
/// sensitive credentials and must always be redacted in logs.
const SENSITIVE_VALUE_FLAGS: &[&str] = &[
    "--cookie",
    "--ipc-token",
    "--token",
    "--auth-token",
    "--password",
    "--passwd",
    "--secret",
    "--session",
];

/// Sanitizes command-line arguments prior to logging so cookies, IPC session
/// tokens, and embedded credentials can never leak to disk or UI rings.
pub fn sanitize_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut redact_next = false;

    for arg in args {
        if redact_next {
            out.push("<redacted>".to_owned());
            redact_next = false;
            continue;
        }

        let lower = arg.to_ascii_lowercase();
        if SENSITIVE_VALUE_FLAGS.iter().any(|&f| lower == f) {
            out.push(arg.clone());
            redact_next = true;
            continue;
        }

        if let Some((flag, _val)) = arg.split_once('=') {
            let flag_lower = flag.to_ascii_lowercase();
            if SENSITIVE_VALUE_FLAGS.iter().any(|&f| flag_lower == f) {
                out.push(format!("{flag}=<redacted>"));
                continue;
            }
        }

        out.push(redact_sensitive(arg));
    }

    out
}

/// Builds an initial [`TelemetrySnapshot`] populated with configured limits and
/// performance metadata.
pub fn initial_snapshot(settings: &AppSettings) -> TelemetrySnapshot {
    TelemetrySnapshot {
        timestamp_ms: unix_millis(),
        state: EngineState::Stopped,
        pid: None,
        memory: MemorySample::default(),
        uptime_secs: 0,
        fps: 0.0,
        target_fps: settings.performance.target_fps,
        speed_multiplier: settings.performance.speed,
        headless_render_paused: settings.performance.headless_grind_0fps,
        gpu_adapter_name: String::new(),
        gpu_backend: String::new(),
        cache_hits: 0,
        cache_misses: 0,
        cache_bytes: 0,
        total_restarts: 0,
        restarts_in_window: 0,
        soft_limit_bytes: settings.soft_bytes(),
        hard_limit_bytes: settings.hard_bytes(),
        last_message: "等待启动".to_owned(),
        last_error: None,
        ..Default::default()
    }
}

/// Complete launch specification describing which backend process to run, how
/// to isolate its profile directory, and whether it should be contained inside
/// a Win32 [`JobObject`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub backend: EngineBackendKind,
    pub account_id: String,
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    pub profile_dir: PathBuf,
    pub extra_dirs: Vec<PathBuf>,
    pub ipc_port: Option<u16>,
    pub ipc_token: Option<String>,
    pub use_job_object: bool,
}

impl LaunchSpec {
    /// Constructs a [`LaunchSpec`] from `settings.engine.backend` and the
    /// resolved [`RuntimePaths`].
    pub fn from_settings(
        settings: &AppSettings,
        paths: &RuntimePaths,
        account_id: &str,
        ipc_port: Option<u16>,
        ipc_token: Option<String>,
    ) -> Self {
        match settings.engine.backend {
            EngineBackendKind::RustFlash => Self::rust_flash_opt(
                settings,
                paths,
                account_id,
                ipc_port,
                ipc_token,
            ),
            EngineBackendKind::H5Fallback => Self::h5_fallback(settings, paths, account_id),
            EngineBackendKind::Mock => Self::mock(settings, paths, account_id, ipc_port, ipc_token),
        }
    }

    /// Builds a [`LaunchSpec`] for the primary pure-Rust Flash engine
    /// (`aoqi-client.exe`), contained in a Win32 [`JobObject`].
    pub fn rust_flash(
        settings: &AppSettings,
        paths: &RuntimePaths,
        account_id: &str,
        ipc_port: u16,
        ipc_token: impl Into<String>,
    ) -> Self {
        Self::rust_flash_opt(
            settings,
            paths,
            account_id,
            Some(ipc_port),
            Some(ipc_token.into()),
        )
    }

    fn rust_flash_opt(
        settings: &AppSettings,
        paths: &RuntimePaths,
        account_id: &str,
        ipc_port: Option<u16>,
        ipc_token: Option<String>,
    ) -> Self {
        let account_id = sanitize_account_id(account_id);
        let executable = paths.client_exe_path();
        let working_dir = executable
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| paths.root.clone());
        let profile_dir = paths.account_profile_dir(&account_id);

        let mut args = vec!["--account".to_owned(), account_id.clone()];
        if let Some(port) = ipc_port {
            args.push("--ipc-port".to_owned());
            args.push(port.to_string());
        }
        if let Some(ref token) = ipc_token {
            if !token.is_empty() {
                args.push("--ipc-token".to_owned());
                args.push(token.clone());
            }
        }
        args.push("--root".to_owned());
        args.push(paths.root.to_string_lossy().into_owned());
        args.extend(AppSettings::split_args(&settings.engine.extra_args));

        let extra_dirs = vec![
            paths.logs_dir.clone(),
            paths.data_dir.clone(),
            paths.cache_dir.clone(),
            paths.replays_dir.clone(),
            paths.profiles_dir.clone(),
            profile_dir.clone(),
            paths.account_save_dir(&account_id),
            paths.account_cache_dir(&account_id),
        ];

        Self {
            backend: EngineBackendKind::RustFlash,
            account_id,
            executable,
            args,
            working_dir,
            profile_dir,
            extra_dirs,
            ipc_port,
            ipc_token,
            use_job_object: true,
        }
    }

    /// Builds a [`LaunchSpec`] for the Chromium H5 fallback backend (`msedge.exe`
    /// or `chrome.exe`), launched detached with NO [`JobObject`] so Chromium
    /// renderer sandboxes never stall.
    pub fn h5_fallback(settings: &AppSettings, paths: &RuntimePaths, account_id: &str) -> Self {
        let account_id = sanitize_account_id(account_id);
        let browser_raw = settings.engine.browser_path.trim();
        let executable = if browser_raw.is_empty() {
            PathBuf::from(detect_default_browser_path())
        } else {
            paths.resolve_path(browser_raw)
        };
        let working_dir = executable
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| paths.root.clone());

        let profile_dir = if account_id == "default" {
            paths.h5_profile_dir()
        } else {
            paths.account_profile_dir(&account_id).join("h5_profile")
        };

        let mut args = settings.h5_browser_args(paths);
        if account_id != "default" {
            let user_data_arg = format!("--user-data-dir={}", profile_dir.display());
            if let Some(existing) = args
                .iter_mut()
                .find(|arg| arg.starts_with("--user-data-dir="))
            {
                *existing = user_data_arg;
            } else {
                args.push(user_data_arg);
            }
        }

        let extra_dirs = vec![
            paths.logs_dir.clone(),
            paths.data_dir.clone(),
            paths.profiles_dir.clone(),
            profile_dir.clone(),
        ];

        Self {
            backend: EngineBackendKind::H5Fallback,
            account_id,
            executable,
            args,
            working_dir,
            profile_dir,
            extra_dirs,
            ipc_port: None,
            ipc_token: None,
            use_job_object: false,
        }
    }

    /// Builds a [`LaunchSpec`] for `aoqi-mock-engine.exe` inside a Win32
    /// [`JobObject`] for deterministic memory-leak and circuit-breaker QA.
    pub fn mock(
        settings: &AppSettings,
        paths: &RuntimePaths,
        account_id: &str,
        ipc_port: Option<u16>,
        ipc_token: Option<String>,
    ) -> Self {
        let account_id = sanitize_account_id(account_id);
        let executable = paths.mock_engine_path();
        let working_dir = executable
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| paths.root.clone());
        let profile_dir = paths.account_profile_dir(&account_id);

        let mut args = vec!["--account".to_owned(), account_id.clone()];
        if let Some(port) = ipc_port {
            args.push("--ipc-port".to_owned());
            args.push(port.to_string());
        }
        if let Some(ref token) = ipc_token {
            if !token.is_empty() {
                args.push("--ipc-token".to_owned());
                args.push(token.clone());
            }
        }
        args.push("--root".to_owned());
        args.push(paths.root.to_string_lossy().into_owned());
        args.extend(AppSettings::split_args(&settings.engine.extra_args));

        let extra_dirs = vec![
            paths.logs_dir.clone(),
            paths.data_dir.clone(),
            paths.profiles_dir.clone(),
            profile_dir.clone(),
        ];

        Self {
            backend: EngineBackendKind::Mock,
            account_id,
            executable,
            args,
            working_dir,
            profile_dir,
            extra_dirs,
            ipc_port,
            ipc_token,
            use_job_object: true,
        }
    }

    /// Constructs a custom [`LaunchSpec`] (primarily for automated tests and
    /// diagnostic harness binaries).
    pub fn custom(
        backend: EngineBackendKind,
        account_id: &str,
        executable: PathBuf,
        args: Vec<String>,
        working_dir: PathBuf,
        profile_dir: PathBuf,
    ) -> Self {
        let account_id = sanitize_account_id(account_id);
        let extra_dirs = vec![profile_dir.clone()];
        Self {
            backend,
            account_id,
            executable,
            args,
            working_dir,
            profile_dir,
            extra_dirs,
            ipc_port: None,
            ipc_token: None,
            use_job_object: backend != EngineBackendKind::H5Fallback,
        }
    }

    /// Appends extra CLI arguments to this launch specification.
    pub fn with_extra_args(mut self, extra: impl IntoIterator<Item = String>) -> Self {
        self.args.extend(extra);
        self
    }

    /// Returns a log-safe copy of `self.args` with sensitive values redacted.
    pub fn sanitized_args(&self) -> Vec<String> {
        sanitize_args(&self.args)
    }

    pub fn backend_label_zh(&self) -> &'static str {
        match self.backend {
            EngineBackendKind::RustFlash => "Rust Flash 引擎",
            EngineBackendKind::H5Fallback => "H5 客户端",
            EngineBackendKind::Mock => "测试模拟引擎",
        }
    }
}

/// Lifecycle and tuning commands accepted by [`Supervisor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisorCommand {
    Start,
    Stop,
    Restart,
    TrimNow,
    UpdateLimits { soft_mb: u64, hard_mb: u64 },
    Shutdown,
}

/// Process handle abstraction allowing `H5Fallback` to launch detached via
/// `ShellExecuteExW` while `RustFlash` and `Mock` use `std::process::Child`.
enum ManagedChild {
    Std(Child),
    #[cfg(windows)]
    Shell(isize),
}

impl ManagedChild {
    fn id(&self) -> u32 {
        match self {
            Self::Std(c) => c.id(),
            #[cfg(windows)]
            Self::Shell(h) => aoqi_win32::handle_process_id(*h),
        }
    }

    #[cfg(windows)]
    fn raw_handle(&self) -> isize {
        use std::os::windows::io::AsRawHandle;
        match self {
            Self::Std(c) => c.as_raw_handle() as isize,
            Self::Shell(h) => *h,
        }
    }

    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        match self {
            Self::Std(c) => match c.try_wait()? {
                Some(status) => Ok(Some(status.code().unwrap_or(-1))),
                None => Ok(None),
            },
            #[cfg(windows)]
            Self::Shell(h) => match aoqi_win32::handle_try_wait(*h)? {
                Some(code) => Ok(Some(code as i32)),
                None => Ok(None),
            },
        }
    }

    fn wait(&mut self) -> io::Result<i32> {
        match self {
            Self::Std(c) => Ok(c.wait()?.code().unwrap_or(-1)),
            #[cfg(windows)]
            Self::Shell(h) => Ok(aoqi_win32::handle_wait(*h)? as i32),
        }
    }

    fn kill(&mut self) -> io::Result<()> {
        match self {
            Self::Std(c) => c.kill(),
            #[cfg(windows)]
            Self::Shell(h) => aoqi_win32::handle_terminate(*h, 1),
        }
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Self::Shell(h) = self {
            aoqi_win32::close_raw_handle(*h);
        }
    }
}

/// Active background supervisor handle for one engine instance.
///
/// Dropping `Supervisor` synchronously shuts down its background worker thread
/// and terminates any managed child process / Job Object / process tree,
/// guaranteeing zero orphan processes.
pub struct Supervisor {
    spec: LaunchSpec,
    pub snapshot: Arc<Mutex<TelemetrySnapshot>>,
    pub logger: Logger,
    history: Option<TelemetryHistory>,
    tx: Sender<SupervisorCommand>,
    join: Option<JoinHandle<()>>,
}

impl Supervisor {
    /// Spawns a new background supervisor thread for `spec`.
    pub fn spawn(
        spec: LaunchSpec,
        mut settings: AppSettings,
        paths: RuntimePaths,
        logger: Logger,
        history: Option<TelemetryHistory>,
        autostart: bool,
    ) -> Self {
        settings.normalize();

        // Automatically attach bounded CSV telemetry when CSV logging is
        // enabled and the logger is file-backed (keeping in-memory test
        // loggers side-effect free unless the caller enabled CSV explicitly).
        if let (Some(ref hist), Some(logs_dir)) = (&history, logger.logs_dir()) {
            if settings.memory_csv {
                if let Err(err) = hist.enable_csv(&logs_dir, settings.log_max_mb) {
                    logger.log_src(
                        LogLevel::Warn,
                        "supervisor",
                        format!("启用 memory.csv 失败：{err}"),
                    );
                }
            }
        }

        let snapshot = Arc::new(Mutex::new(initial_snapshot(&settings)));
        let (tx, rx) = mpsc::channel();

        let worker_spec = spec.clone();
        let worker_snapshot = Arc::clone(&snapshot);
        let worker_logger = logger.clone();
        let worker_history = history.clone();

        let thread_name = format!("aoqi-sup-{}", spec.account_id);
        let join = thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                let mut worker = Worker::new(
                    worker_spec,
                    settings,
                    paths,
                    worker_snapshot,
                    worker_logger,
                    worker_history,
                    autostart,
                );
                worker.run(rx);
            })
            .expect("无法创建内存守护线程");

        Self {
            spec,
            snapshot,
            logger,
            history,
            tx,
            join: Some(join),
        }
    }

    /// Sends an asynchronous lifecycle or tuning command to the worker thread.
    pub fn send(&self, command: SupervisorCommand) {
        let _ = self.tx.send(command);
    }

    /// Returns a cloned copy of the latest [`TelemetrySnapshot`].
    pub fn snapshot(&self) -> TelemetrySnapshot {
        self.snapshot
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    /// Returns a shared handle to the live [`TelemetrySnapshot`].
    pub fn snapshot_handle(&self) -> Arc<Mutex<TelemetrySnapshot>> {
        Arc::clone(&self.snapshot)
    }

    /// Returns the optional [`TelemetryHistory`] attached to this supervisor.
    pub fn history(&self) -> Option<&TelemetryHistory> {
        self.history.as_ref()
    }

    /// Returns the [`LaunchSpec`] managed by this supervisor.
    pub fn spec(&self) -> &LaunchSpec {
        &self.spec
    }

    /// Returns the sanitized account ID managed by this supervisor.
    pub fn account_id(&self) -> &str {
        &self.spec.account_id
    }

    /// Merges engine-reported runtime telemetry (FPS, GPU info, cache stats)
    /// from `aoqi-ipc` into the shared snapshot without clobbering OS memory or
    /// process-supervision fields.
    pub fn merge_engine_telemetry(
        &self,
        fps: f32,
        target_fps: u32,
        speed_multiplier: u8,
        headless_render_paused: bool,
        gpu_adapter_name: Option<String>,
        gpu_backend: Option<String>,
        cache_hits: u64,
        cache_misses: u64,
        cache_bytes: u64,
    ) {
        if let Ok(mut snap) = self.snapshot.lock() {
            snap.timestamp_ms = unix_millis();
            snap.fps = fps;
            snap.target_fps = target_fps;
            snap.speed_multiplier = speed_multiplier;
            snap.headless_render_paused = headless_render_paused;
            if let Some(adapter) = gpu_adapter_name {
                snap.gpu_adapter_name = adapter;
            }
            if let Some(backend) = gpu_backend {
                snap.gpu_backend = backend;
            }
            snap.cache_hits = cache_hits;
            snap.cache_misses = cache_misses;
            snap.cache_bytes = cache_bytes;
        }
    }

    /// Synchronously stops any running engine process and joins the supervisor
    /// worker thread. Idempotent across multiple calls and [`Drop`].
    pub fn shutdown(&mut self) {
        let _ = self.tx.send(SupervisorCommand::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Worker {
    spec: LaunchSpec,
    settings: AppSettings,
    paths: RuntimePaths,
    snapshot: Arc<Mutex<TelemetrySnapshot>>,
    logger: Logger,
    history: Option<TelemetryHistory>,
    guard: MemoryGuard,
    hang_detector: HangDetector,
    circuit_breaker: RestartCircuitBreaker,
    job: Option<JobObject>,
    job_needs_recreate: bool,
    child: Option<ManagedChild>,
    started_at: Option<Instant>,
    next_sample_at: Option<Instant>,
    next_launch_at: Option<Instant>,
    pending_auto_launch: bool,
    peak_private_bytes: u64,
    peak_working_set_bytes: u64,
    hard_limit_logged: bool,
    last_maintenance: Instant,
    log_source: String,
}

impl Worker {
    fn new(
        spec: LaunchSpec,
        settings: AppSettings,
        paths: RuntimePaths,
        snapshot: Arc<Mutex<TelemetrySnapshot>>,
        logger: Logger,
        history: Option<TelemetryHistory>,
        autostart: bool,
    ) -> Self {
        let guard = MemoryGuard::new(
            settings.soft_bytes(),
            settings.hard_bytes(),
            settings.memory.sustain_samples,
            Duration::from_millis(settings.memory.grace_ms),
            Duration::from_millis(settings.memory.trim_interval_ms),
        );
        let hang_grace_ms = if spec.backend == EngineBackendKind::Mock {
            settings.memory.grace_ms
        } else {
            settings.memory.grace_ms.max(MIN_HANG_GRACE_MS)
        };
        let hang_detector = HangDetector::new(
            Duration::from_millis(hang_grace_ms),
            HANG_SAMPLES_TO_RESTART,
        );
        let circuit_breaker = RestartCircuitBreaker::new(
            settings.memory.max_restarts,
            Duration::from_millis(settings.memory.restart_window_ms),
        );
        let log_source = format!("supervisor:{}", spec.account_id);

        let worker = Self {
            spec,
            settings,
            paths,
            snapshot,
            logger,
            history,
            guard,
            hang_detector,
            circuit_breaker,
            job: None,
            job_needs_recreate: false,
            child: None,
            started_at: None,
            next_sample_at: None,
            next_launch_at: autostart.then(Instant::now),
            pending_auto_launch: false,
            peak_private_bytes: 0,
            peak_working_set_bytes: 0,
            hard_limit_logged: false,
            last_maintenance: Instant::now(),
            log_source,
        };

        worker.log_info(format!(
            "守护进程已就绪：账号={}，后端={:?}，软上限 {} MB，硬上限 {} MB，连续 {} 次命中后自动回收",
            worker.spec.account_id,
            worker.spec.backend,
            worker.settings.memory.soft_limit_mb,
            worker.settings.memory.hard_limit_mb,
            worker.settings.memory.sustain_samples
        ));
        for warning in &worker.settings.warnings {
            worker.log_warn(warning);
        }
        worker
    }

    fn log_info(&self, message: impl AsRef<str>) {
        self.logger
            .log_src(LogLevel::Info, &self.log_source, message.as_ref());
    }

    fn log_warn(&self, message: impl AsRef<str>) {
        self.logger
            .log_src(LogLevel::Warn, &self.log_source, message.as_ref());
    }

    fn log_error(&self, message: impl AsRef<str>) {
        self.logger
            .log_src(LogLevel::Error, &self.log_source, message.as_ref());
    }

    fn push_history_snapshot(&self) {
        if let Some(ref history) = self.history {
            if let Ok(snap) = self.snapshot.lock() {
                history.push(snap.clone());
            }
        }
    }

    fn set_state(&mut self, state: EngineState, message: impl AsRef<str>) {
        let safe_msg = redact_sensitive(message.as_ref());
        if let Ok(mut snap) = self.snapshot.lock() {
            snap.timestamp_ms = unix_millis();
            snap.state = state;
            snap.last_message = safe_msg;
        }
    }

    fn set_failed(&mut self, message: impl AsRef<str>) {
        let safe_msg = redact_sensitive(message.as_ref());
        if let Ok(mut snap) = self.snapshot.lock() {
            snap.timestamp_ms = unix_millis();
            snap.state = EngineState::Failed;
            snap.pid = None;
            snap.last_message = safe_msg.clone();
            snap.last_error = Some(safe_msg);
        }
        self.push_history_snapshot();
    }

    fn run(&mut self, rx: Receiver<SupervisorCommand>) {
        loop {
            let command = match rx.recv_timeout(LOOP_SLICE) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => Some(SupervisorCommand::Shutdown),
            };
            if let Some(command) = command {
                match command {
                    SupervisorCommand::Start => self.cmd_start(),
                    SupervisorCommand::Stop => self.cmd_stop(),
                    SupervisorCommand::Restart => self.cmd_restart(),
                    SupervisorCommand::TrimNow => self.cmd_trim_now(),
                    SupervisorCommand::UpdateLimits { soft_mb, hard_mb } => {
                        self.cmd_update_limits(soft_mb, hard_mb);
                    }
                    SupervisorCommand::Shutdown => {
                        self.cmd_stop();
                        self.job = None;
                        break;
                    }
                }
            }
            self.tick();
        }
        self.log_info("内存守护线程退出");
    }

    fn tick(&mut self) {
        let now = Instant::now();

        let exit_code = match self.child.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(Some(code)) => Some(code),
                Ok(None) => None,
                Err(err) => {
                    self.log_warn(format!("查询引擎退出状态失败：{err}"));
                    None
                }
            },
            None => None,
        };
        if let Some(code) = exit_code {
            self.on_engine_exit(code);
        }

        if self.child.is_some() && self.next_sample_at.map(|t| now >= t).unwrap_or(false) {
            self.sample(now);
            self.next_sample_at =
                Some(Instant::now() + Duration::from_millis(self.settings.memory.poll_ms));
        }

        if self.child.is_none() && self.next_launch_at.map(|t| now >= t).unwrap_or(false) {
            let auto = self.pending_auto_launch;
            self.launch(auto);
        }

        if now.saturating_duration_since(self.last_maintenance) >= MAINTENANCE_INTERVAL {
            self.logger.maintain();
            if let Some(ref history) = self.history {
                history.maintain_csv();
            }
            self.last_maintenance = now;
        }
    }

    fn cmd_start(&mut self) {
        if self.child.is_some() {
            self.set_state(EngineState::Running, "引擎已经在运行");
            return;
        }
        let was_failed = self
            .snapshot
            .lock()
            .map(|s| s.state == EngineState::Failed)
            .unwrap_or(false);
        if was_failed {
            self.circuit_breaker.reset_window();
        }
        self.next_launch_at = Some(Instant::now());
        self.pending_auto_launch = false;
    }

    fn cmd_stop(&mut self) {
        let had_scheduled_restart = self.next_launch_at.is_some();
        self.next_launch_at = None;
        self.pending_auto_launch = false;
        if self.child.is_some() {
            self.terminate_child(1);
            self.log_info("用户停止引擎");
        } else if had_scheduled_restart {
            self.log_info("用户取消了等待中的自动重启");
        }
        self.clear_process_snapshot();
        self.set_state(EngineState::Stopped, "已手动停止，可随时重新启动");
        self.push_history_snapshot();
    }

    fn cmd_restart(&mut self) {
        let was_failed = self
            .snapshot
            .lock()
            .map(|s| s.state == EngineState::Failed)
            .unwrap_or(false);
        if was_failed {
            self.circuit_breaker.reset_window();
        }
        self.next_launch_at = None;
        self.pending_auto_launch = false;
        if self.child.is_some() {
            self.terminate_child(1);
            self.log_info("用户请求重启引擎");
        }
        self.hang_detector.reset();
        self.guard.reset();
        self.next_launch_at = Some(Instant::now());
    }

    fn cmd_trim_now(&mut self) {
        if self.child.is_none() {
            self.log_info("当前没有运行中的引擎进程，跳过手动内存整理");
            if let Ok(mut snap) = self.snapshot.lock() {
                snap.timestamp_ms = unix_millis();
                snap.last_message = "引擎未运行，无法整理工作集".to_owned();
            }
            return;
        }
        match self.trim_active_process() {
            Ok(()) => {
                self.log_info("已手动触发 Windows 工作集内存整理");
                if let Ok(mut snap) = self.snapshot.lock() {
                    snap.timestamp_ms = unix_millis();
                    snap.last_message = "已手动请求 Windows 回收工作集".to_owned();
                }
            }
            Err(err) => {
                self.log_warn(format!("手动整理工作集失败：{err}"));
                if let Ok(mut snap) = self.snapshot.lock() {
                    snap.timestamp_ms = unix_millis();
                    snap.last_message = format!("整理工作集失败：{err}");
                }
            }
        }
    }

    fn cmd_update_limits(&mut self, soft_mb: u64, hard_mb: u64) {
        let clamped_soft = soft_mb.clamp(128, 1_048_576);
        let mut clamped_hard = hard_mb.clamp(256, 1_048_576);
        if clamped_hard <= clamped_soft {
            clamped_hard = clamped_soft.saturating_add(256);
            self.log_warn(format!(
                "UpdateLimits 参数修正：hard_mb 必须大于 soft_mb，已调整为 {clamped_hard} MB"
            ));
        }

        self.settings.memory.soft_limit_mb = clamped_soft;
        self.settings.memory.hard_limit_mb = clamped_hard;
        let soft_bytes = self.settings.soft_bytes();
        let hard_bytes = self.settings.hard_bytes();
        self.guard.update_limits(soft_bytes, hard_bytes);
        self.hard_limit_logged = false;

        if self.child.is_none() {
            self.job = None;
            self.job_needs_recreate = false;
        } else {
            self.job_needs_recreate = true;
        }

        let msg = format!("已更新内存上限：软上限 {clamped_soft} MB，硬上限 {clamped_hard} MB");
        self.log_info(&msg);
        if let Ok(mut snap) = self.snapshot.lock() {
            snap.timestamp_ms = unix_millis();
            snap.soft_limit_bytes = soft_bytes;
            snap.hard_limit_bytes = hard_bytes;
            snap.last_message = msg;
        }
    }

    fn clear_process_snapshot(&mut self) {
        self.peak_private_bytes = 0;
        self.peak_working_set_bytes = 0;
        if let Ok(mut snap) = self.snapshot.lock() {
            snap.timestamp_ms = unix_millis();
            snap.pid = None;
            snap.memory = MemorySample::default();
            snap.uptime_secs = 0;
            snap.fps = 0.0;
        }
    }

    fn ensure_job(&mut self) -> io::Result<()> {
        if self.job_needs_recreate {
            self.job = None;
            self.job_needs_recreate = false;
        }
        if self.job.is_some() {
            return Ok(());
        }
        let limit = self.settings.job_limit_bytes();
        match JobObject::new(limit) {
            Ok(job) => {
                match limit {
                    Some(bytes) => self.log_info(format!(
                        "已创建 Job Object：总提交内存硬上限 {} MB，启动器退出时自动终止引擎",
                        bytes / MB
                    )),
                    None => self.log_info("已创建 Job Object：未启用内存硬上限，仅启用退出联杀"),
                }
                self.job = Some(job);
                Ok(())
            }
            Err(first) if limit.is_some() => {
                self.log_warn(format!(
                    "设置 Job Object 内存上限失败（{first}），降级为仅启用退出联杀"
                ));
                let job = JobObject::new(None)?;
                self.job = Some(job);
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    fn launch(&mut self, automatic: bool) {
        self.next_launch_at = None;
        self.pending_auto_launch = false;

        let engine_label = self.spec.backend_label_zh();
        if !self.spec.executable.is_file() {
            let msg = format!(
                "找不到运行程序：{}。请检查后端可执行文件路径配置。",
                self.spec.executable.display()
            );
            self.log_error(&msg);
            self.set_failed(msg);
            return;
        }

        let mut dirs = Vec::with_capacity(self.spec.extra_dirs.len() + 3);
        dirs.push(self.paths.logs_dir.clone());
        dirs.push(self.spec.profile_dir.clone());
        if !self.spec.working_dir.as_os_str().is_empty() && !self.spec.working_dir.is_dir() {
            dirs.push(self.spec.working_dir.clone());
        }
        dirs.extend(self.spec.extra_dirs.iter().cloned());
        for dir in &dirs {
            if !dir.as_os_str().is_empty() {
                if let Err(err) = fs::create_dir_all(dir) {
                    let msg = format!("创建运行数据目录失败 {}：{err}", dir.display());
                    self.log_error(&msg);
                    self.set_failed(msg);
                    return;
                }
            }
        }

        if self.spec.use_job_object {
            if let Err(err) = self.ensure_job() {
                let msg = format!("创建 Job Object 失败：{err}");
                self.log_error(&msg);
                self.set_failed(msg);
                return;
            }
        } else {
            self.log_info(
                "H5 模式使用 detached 启动 + Toolhelp 进程树聚合与整树终止（不纳入 Job Object，避免 Chromium 渲染器卡死）",
            );
        }

        self.clear_process_snapshot();
        if let Ok(mut snap) = self.snapshot.lock() {
            snap.last_error = None;
        }
        self.set_state(
            EngineState::Starting,
            if automatic {
                format!("正在重新启动{engine_label}…")
            } else {
                format!("正在启动{engine_label}…")
            },
        );

        let safe_args = self.spec.sanitized_args();
        self.log_info(format!(
            "启动引擎：{} {}",
            self.spec.executable.display(),
            safe_args.join(" ")
        ));

        let spawned: io::Result<ManagedChild> = if self.spec.backend == EngineBackendKind::H5Fallback
        {
            #[cfg(windows)]
            {
                aoqi_win32::shell_execute_detached(
                    self.spec.executable.as_os_str(),
                    &self.spec.args,
                    &self.spec.working_dir,
                )
                .map(ManagedChild::Shell)
            }
            #[cfg(not(windows))]
            {
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "H5 detached ShellExecute backend is Windows-only",
                ))
            }
        } else {
            let mut command = ProcessCommand::new(&self.spec.executable);
            command
                .args(&self.spec.args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .current_dir(&self.spec.working_dir);
            command.spawn().map(ManagedChild::Std)
        };

        let mut child = match spawned {
            Ok(child) => child,
            Err(err) => {
                let msg = format!("启动{engine_label}失败：{err}");
                self.log_error(&msg);
                self.set_failed(msg);
                return;
            }
        };

        #[cfg(windows)]
        if self.spec.use_job_object {
            if let Some(job) = self.job.as_ref() {
                if let Err(err) = job.assign_handle(child.raw_handle()) {
                    let _ = child.kill();
                    let _ = child.wait();
                    let msg = format!("把{engine_label}加入内存守护 Job 失败：{err}");
                    self.log_error(&msg);
                    self.set_failed(msg);
                    return;
                }
            }
        }

        let pid = child.id();
        let now = Instant::now();
        self.child = Some(child);
        self.started_at = Some(now);
        let first_sample_delay = if self.spec.backend == EngineBackendKind::H5Fallback {
            H5_FIRST_SAMPLE_DELAY
        } else {
            Duration::from_millis(500).min(Duration::from_millis(self.settings.memory.poll_ms))
        };
        self.next_sample_at = Some(now + first_sample_delay);
        self.guard.reset();
        self.hang_detector.reset();
        self.peak_private_bytes = 0;
        self.peak_working_set_bytes = 0;
        self.hard_limit_logged = false;

        let restarts_in_window = self.circuit_breaker.active_count(now);
        let total_restarts = self.circuit_breaker.total_restarts();
        if let Ok(mut snap) = self.snapshot.lock() {
            snap.timestamp_ms = unix_millis();
            snap.state = EngineState::Running;
            snap.pid = Some(pid);
            snap.memory = MemorySample::default();
            snap.uptime_secs = 0;
            snap.last_error = None;
            snap.total_restarts = total_restarts;
            snap.restarts_in_window = restarts_in_window;
            snap.soft_limit_bytes = self.settings.soft_bytes();
            snap.hard_limit_bytes = self.settings.hard_bytes();
            snap.last_message = if automatic {
                format!("{engine_label}已重新启动，PID {pid}")
            } else {
                format!("{engine_label}已启动，PID {pid}")
            };
        }
        self.log_info(format!("{engine_label}已启动，PID={pid}"));
        self.push_history_snapshot();
    }

    fn sample(&mut self, now: Instant) {
        let Some(started_at) = self.started_at else {
            return;
        };
        let uptime = now.saturating_duration_since(started_at);
        let Some(pid) = self.child.as_ref().map(ManagedChild::id) else {
            return;
        };

        #[cfg(windows)]
        let sample_result = if self.spec.use_job_object {
            match self.job.as_ref() {
                Some(job) => job.sample_memory(),
                None => Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "缺少 Job Object",
                )),
            }
        } else {
            aoqi_win32::sample_process_tree(pid)
        };
        #[cfg(not(windows))]
        let sample_result: io::Result<MemorySample> = Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows-only supervisor",
        ));

        let sample = match sample_result {
            Ok(s) => s,
            Err(err) => {
                if self.child.is_some() {
                    self.log_warn(format!("读取引擎内存失败：{err}"));
                }
                return;
            }
        };

        self.peak_private_bytes = self
            .peak_private_bytes
            .max(sample.private_bytes)
            .max(sample.peak_private_bytes);
        self.peak_working_set_bytes = self
            .peak_working_set_bytes
            .max(sample.working_set_bytes)
            .max(sample.peak_working_set_bytes);

        let recorded_sample = MemorySample {
            private_bytes: sample.private_bytes,
            working_set_bytes: sample.working_set_bytes,
            peak_private_bytes: self.peak_private_bytes,
            peak_working_set_bytes: self.peak_working_set_bytes,
        };

        let restarts_in_window = self.circuit_breaker.active_count(now);
        let total_restarts = self.circuit_breaker.total_restarts();
        if let Ok(mut snap) = self.snapshot.lock() {
            snap.timestamp_ms = unix_millis();
            snap.memory = recorded_sample;
            snap.uptime_secs = uptime.as_secs();
            snap.total_restarts = total_restarts;
            snap.restarts_in_window = restarts_in_window;
            snap.soft_limit_bytes = self.settings.soft_bytes();
            snap.hard_limit_bytes = self.settings.hard_bytes();
        }

        if !self.settings.memory.auto_restart
            && recorded_sample.private_bytes >= self.settings.hard_bytes()
        {
            if !self.hard_limit_logged {
                self.hard_limit_logged = true;
                self.log_warn(format!(
                    "私有提交 {} MB 已超过硬上限 {} MB，但 auto_restart=false；不会自动重启",
                    recorded_sample.private_bytes / MB,
                    self.settings.memory.hard_limit_mb
                ));
            }
            if let Ok(mut snap) = self.snapshot.lock() {
                snap.last_message = "已超过硬上限（自动重启已关闭）".to_owned();
            }
        } else if recorded_sample.private_bytes < self.settings.hard_bytes() {
            self.hard_limit_logged = false;
        }

        let action = self.guard.observe(
            recorded_sample.private_bytes,
            uptime,
            now,
            self.settings.memory.trim_on_soft,
        );
        match action {
            GuardAction::Normal => {
                if self.hang_detector.consecutive_hung() == 0 {
                    if let Ok(mut snap) = self.snapshot.lock() {
                        snap.last_message = "运行中，内存处于安全范围".to_owned();
                    }
                }
            }
            GuardAction::Soft => {
                if let Ok(mut snap) = self.snapshot.lock() {
                    snap.last_message = format!(
                        "私有提交 {} MB 高于软上限 {} MB",
                        recorded_sample.private_bytes / MB,
                        self.settings.memory.soft_limit_mb
                    );
                }
            }
            GuardAction::Trim => match self.trim_active_process() {
                Ok(()) => {
                    self.log_info(format!(
                        "工作集整理：私有提交 {} MB，工作集 {} MB；私有提交不会因此下降",
                        recorded_sample.private_bytes / MB,
                        recorded_sample.working_set_bytes / MB
                    ));
                    if let Ok(mut snap) = self.snapshot.lock() {
                        snap.last_message = "已请求 Windows 回收工作集；继续观察私有提交".to_owned();
                    }
                }
                Err(err) => self.log_warn(format!("整理工作集失败：{err}")),
            },
            GuardAction::Restart => {
                if self.settings.memory.auto_restart {
                    self.push_history_snapshot();
                    self.trigger_auto_restart(
                        format!(
                            "私有提交 {} MB 连续 {} 次超过硬上限 {} MB",
                            recorded_sample.private_bytes / MB,
                            self.settings.memory.sustain_samples,
                            self.settings.memory.hard_limit_mb
                        ),
                        now,
                    );
                    return;
                }
            }
        }

        // WM_NULL responsiveness probe (ignored during startup grace period and
        // for headless processes that have never shown a visible window).
        #[cfg(windows)]
        {
            let responsiveness = if self.spec.use_job_object {
                self.job
                    .as_ref()
                    .map(JobObject::responsiveness)
                    .unwrap_or(Responsiveness::NoWindow)
            } else {
                aoqi_win32::process_tree_responsiveness(pid)
            };

            match self.hang_detector.observe(responsiveness, uptime) {
                HangAction::Healthy => {}
                HangAction::Warning { consecutive_hung } => {
                    self.log_warn(format!(
                        "引擎窗口无响应（连续第 {consecutive_hung} 次，单次探测超时 900 ms）"
                    ));
                    if let Ok(mut snap) = self.snapshot.lock() {
                        snap.last_message = "检测到游戏窗口无响应，正在确认".to_owned();
                    }
                }
                HangAction::Restart { consecutive_hung } => {
                    if self.settings.memory.auto_restart {
                        self.push_history_snapshot();
                        self.trigger_auto_restart(
                            format!("引擎窗口连续 {consecutive_hung} 次无响应"),
                            now,
                        );
                        return;
                    } else if let Ok(mut snap) = self.snapshot.lock() {
                        snap.last_message = format!(
                            "引擎窗口无响应（连续 {consecutive_hung} 次，自动重启已关闭）"
                        );
                    }
                }
            }
        }

        self.push_history_snapshot();
    }

    fn trim_active_process(&self) -> io::Result<()> {
        #[cfg(windows)]
        {
            let Some(child) = self.child.as_ref() else {
                return Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "引擎未运行",
                ));
            };
            aoqi_win32::trim_working_set_handle(child.raw_handle())
        }
        #[cfg(not(windows))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "trim_working_set is Windows-only",
            ))
        }
    }

    fn trigger_auto_restart(&mut self, reason: String, now: Instant) {
        if !self.circuit_breaker.try_record(now) {
            let active = self.circuit_breaker.active_count(now);
            let msg = format!(
                "{reason}；{} 毫秒内已自动重启 {} 次，达到上限 {}，停止重试。请检查引擎或调高限额。",
                self.settings.memory.restart_window_ms,
                active,
                self.settings.memory.max_restarts
            );
            self.log_error(&msg);
            self.terminate_child(70);
            self.next_launch_at = None;
            self.pending_auto_launch = false;
            self.clear_process_snapshot();
            if let Ok(mut snap) = self.snapshot.lock() {
                snap.restarts_in_window = active;
                snap.total_restarts = self.circuit_breaker.total_restarts();
            }
            self.set_failed(msg);
            return;
        }

        self.terminate_child(71);
        let total = self.circuit_breaker.total_restarts();
        let active = self.circuit_breaker.active_count(now);
        let cooldown = Duration::from_millis(self.settings.memory.restart_cooldown_ms);
        self.next_launch_at = Some(now + cooldown);
        self.pending_auto_launch = true;
        self.clear_process_snapshot();

        self.log_warn(format!(
            "自动恢复已安排：{reason}；{} ms 后重启，第 {total} 次（窗口内 {active} 次）",
            self.settings.memory.restart_cooldown_ms
        ));
        self.set_state(
            EngineState::Restarting,
            format!("{reason}，即将自动重启（第 {total} 次）"),
        );
        if let Ok(mut snap) = self.snapshot.lock() {
            snap.total_restarts = total;
            snap.restarts_in_window = active;
            snap.pid = None;
        }
        self.push_history_snapshot();
    }

    fn on_engine_exit(&mut self, code: i32) {
        let root_pid = self.child.as_ref().map(ManagedChild::id);
        let was_restarting = self
            .snapshot
            .lock()
            .map(|s| s.state == EngineState::Restarting)
            .unwrap_or(false);

        #[cfg(windows)]
        if !self.spec.use_job_object {
            if let Some(pid) = root_pid {
                let _ = aoqi_win32::terminate_process_tree(pid, 0);
            }
        } else if let Some(job) = self.job.as_ref() {
            let _ = job.terminate(0);
        }

        self.child = None;
        self.started_at = None;
        self.next_sample_at = None;
        self.hang_detector.reset();
        self.guard.reset();
        if self.job_needs_recreate {
            self.job = None;
            self.job_needs_recreate = false;
        }

        if was_restarting {
            return;
        }

        self.clear_process_snapshot();
        let label = self.spec.backend_label_zh();
        if code == 0 {
            self.log_info(format!("{label}正常退出"));
            self.set_state(EngineState::Stopped, "引擎已退出");
            self.push_history_snapshot();
        } else {
            let msg = format!("{label}异常退出，退出码 {code}");
            self.log_error(&msg);
            self.set_failed(msg);
        }
    }

    fn terminate_child(&mut self, exit_code: u32) {
        if let Some(mut child) = self.child.take() {
            let pid = child.id();
            #[cfg(windows)]
            {
                if self.spec.use_job_object {
                    if let Some(job) = self.job.as_ref() {
                        if job.terminate(exit_code).is_err() {
                            let _ = child.kill();
                        }
                    } else {
                        let _ = child.kill();
                    }
                } else if aoqi_win32::terminate_process_tree(pid, exit_code).is_err() {
                    let _ = child.kill();
                }
            }
            #[cfg(not(windows))]
            {
                let _ = (pid, exit_code);
                let _ = child.kill();
            }
            let _ = child.wait();
        }
        self.started_at = None;
        self.next_sample_at = None;
        self.hang_detector.reset();
        self.guard.reset();
        if self.job_needs_recreate {
            self.job = None;
            self.job_needs_recreate = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_root(tag: &str) -> PathBuf {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "aoqi_sup_test_{tag}_{}_{}",
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp root");
        dir
    }

    fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < timeout {
            if pred() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        pred()
    }

    #[test]
    fn launch_spec_rust_flash_builds_client_args_and_uses_job_object() {
        let paths = RuntimePaths::from_root(r"E:\aoqi-root");
        let mut settings = AppSettings::default();
        settings.engine.backend = EngineBackendKind::RustFlash;
        settings.engine.extra_args = "--fps 30".to_owned();

        let spec = LaunchSpec::from_settings(
            &settings,
            &paths,
            "main 01",
            Some(19_876),
            Some("secret_ipc_tok_999".to_owned()),
        );

        assert_eq!(spec.backend, EngineBackendKind::RustFlash);
        assert_eq!(spec.account_id, "main_01");
        assert!(spec.use_job_object);
        assert!(spec
            .executable
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("aoqi-client"));
        assert_eq!(spec.profile_dir, paths.account_profile_dir("main_01"));
        assert_eq!(
            spec.args,
            vec![
                "--account",
                "main_01",
                "--ipc-port",
                "19876",
                "--ipc-token",
                "secret_ipc_tok_999",
                "--root",
                r"E:\aoqi-root",
                "--fps",
                "30",
            ]
        );
        let safe = spec.sanitized_args();
        assert!(!safe.join(" ").contains("secret_ipc_tok_999"));
        assert_eq!(safe[5], "<redacted>");
    }

    #[test]
    fn launch_spec_h5_fallback_disables_job_object_and_isolates_alt_accounts() {
        let paths = RuntimePaths::from_root(r"E:\aoqi-root");
        let mut settings = AppSettings::default();
        settings.engine.backend = EngineBackendKind::H5Fallback;
        settings.engine.browser_path =
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe".to_owned();
        settings.engine.h5_url = "https://aoqi.100bt.com/h5/".to_owned();

        let default_spec =
            LaunchSpec::from_settings(&settings, &paths, "default", None, None);
        assert_eq!(default_spec.backend, EngineBackendKind::H5Fallback);
        assert!(!default_spec.use_job_object);
        assert_eq!(
            default_spec.executable,
            PathBuf::from(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe")
        );
        assert_eq!(default_spec.profile_dir, paths.h5_profile_dir());
        assert!(default_spec
            .args
            .iter()
            .any(|a| a == "--app=https://aoqi.100bt.com/h5/"));
        assert!(default_spec
            .args
            .iter()
            .any(|a| a == &format!("--user-data-dir={}", paths.h5_profile_dir().display())));

        let alt_spec = LaunchSpec::from_settings(&settings, &paths, "alt_2", None, None);
        assert!(!alt_spec.use_job_object);
        assert_eq!(
            alt_spec.profile_dir,
            paths.account_profile_dir("alt_2").join("h5_profile")
        );
        assert_ne!(alt_spec.profile_dir, default_spec.profile_dir);
        assert!(alt_spec
            .args
            .iter()
            .any(|a| a == &format!("--user-data-dir={}", alt_spec.profile_dir.display())));
    }

    #[test]
    fn launch_spec_mock_builds_mock_engine_args_with_job_object() {
        let paths = RuntimePaths::from_root(r"E:\aoqi-root");
        let mut settings = AppSettings::default();
        settings.engine.backend = EngineBackendKind::Mock;
        settings.engine.extra_args = "--leak-mb-per-sec 64 --start-mb 128".to_owned();

        let spec = LaunchSpec::from_settings(
            &settings,
            &paths,
            "qa_slot",
            Some(20_001),
            Some("mock_tok_abc".to_owned()),
        );
        assert_eq!(spec.backend, EngineBackendKind::Mock);
        assert!(spec.use_job_object);
        assert!(spec
            .executable
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("aoqi-mock-engine"));
        assert!(spec.args.contains(&"--leak-mb-per-sec".to_owned()));
        assert!(spec.args.contains(&"64".to_owned()));
        assert!(spec.args.contains(&"--account".to_owned()));
        assert!(spec.args.contains(&"qa_slot".to_owned()));
        assert!(!spec.sanitized_args().join(" ").contains("mock_tok_abc"));
    }

    #[test]
    fn sanitize_args_redacts_cookies_ipc_tokens_and_embedded_secrets() {
        let raw = vec![
            "--account".to_owned(),
            "acc1".to_owned(),
            "--cookie".to_owned(),
            "btst_f_sessionstr=S1; btst_uuid=U1".to_owned(),
            "--ipc-token".to_owned(),
            "hex_secret_256bit".to_owned(),
            "--IPC-TOKEN=inline_secret".to_owned(),
            "--cookie=inline_cookie=123".to_owned(),
            "--password".to_owned(),
            "hunter2".to_owned(),
            "--url=https://aoqi.100bt.com/?token=query_tok&uid=7".to_owned(),
            "--fps".to_owned(),
            "30".to_owned(),
        ];

        let safe = sanitize_args(&raw);
        let joined = safe.join(" ");

        assert!(!joined.contains("S1"));
        assert!(!joined.contains("U1"));
        assert!(!joined.contains("hex_secret_256bit"));
        assert!(!joined.contains("inline_secret"));
        assert!(!joined.contains("inline_cookie"));
        assert!(!joined.contains("hunter2"));
        assert!(!joined.contains("query_tok"));

        assert_eq!(safe[0], "--account");
        assert_eq!(safe[1], "acc1");
        assert_eq!(safe[2], "--cookie");
        assert_eq!(safe[3], "<redacted>");
        assert_eq!(safe[4], "--ipc-token");
        assert_eq!(safe[5], "<redacted>");
        assert_eq!(safe[6], "--IPC-TOKEN=<redacted>");
        assert_eq!(safe[7], "--cookie=<redacted>");
        assert_eq!(safe[8], "--password");
        assert_eq!(safe[9], "<redacted>");
        assert_eq!(
            safe[10],
            "--url=https://aoqi.100bt.com/?token=<redacted>&uid=7"
        );
        assert_eq!(safe[11], "--fps");
        assert_eq!(safe[12], "30");
    }

    #[test]
    fn supervisor_missing_executable_transitions_to_failed_and_records_history() {
        let root = temp_root("missing_exe");
        let paths = RuntimePaths::from_root(&root);
        let mut settings = AppSettings::default();
        settings.memory_csv = false;

        let spec = LaunchSpec::custom(
            EngineBackendKind::Mock,
            "missing_acc",
            root.join("nonexistent-engine.exe"),
            vec!["--ipc-token".to_owned(), "super_secret_tok".to_owned()],
            root.clone(),
            paths.account_profile_dir("missing_acc"),
        );

        let logger = Logger::in_memory();
        let history = TelemetryHistory::new();
        let mut sup = Supervisor::spawn(
            spec,
            settings,
            paths,
            logger.clone(),
            Some(history.clone()),
            true,
        );

        assert!(
            wait_until(Duration::from_secs(3), || {
                sup.snapshot().state == EngineState::Failed
            }),
            "expected Failed state, got {:?}",
            sup.snapshot()
        );
        let snap = sup.snapshot();
        assert!(snap.last_error.as_deref().unwrap_or("").contains("找不到运行程序"));
        assert!(!history.is_empty());
        assert_eq!(history.latest().state, EngineState::Failed);

        // Verify secrets never appear in recent logs.
        for line in logger.recent_lines() {
            assert!(!line.contains("super_secret_tok"));
        }

        sup.shutdown();
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn supervisor_live_job_process_samples_updates_limits_trims_and_drops_cleanly() {
        let root = temp_root("live_job");
        let paths = RuntimePaths::from_root(&root);
        let mut settings = AppSettings::default();
        settings.memory.poll_ms = 250;
        settings.memory.soft_limit_mb = 512;
        settings.memory.hard_limit_mb = 1024;
        settings.memory_csv = true;

        let cmd_exe = std::env::var_os("ComSpec")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe"));

        let spec = LaunchSpec::custom(
            EngineBackendKind::Mock,
            "qa_live",
            cmd_exe,
            vec![
                "/C".to_owned(),
                "ping -n 30 127.0.0.1 >nul".to_owned(),
            ],
            root.clone(),
            paths.account_profile_dir("qa_live"),
        );

        let logger = Logger::new(&paths.logs_dir, 1).expect("file logger");
        let history = TelemetryHistory::new();
        let sup = Supervisor::spawn(
            spec,
            settings,
            paths.clone(),
            logger.clone(),
            Some(history.clone()),
            true,
        );

        // Wait until Running with valid PID and at least one JobObject memory sample.
        assert!(
            wait_until(Duration::from_secs(5), || {
                let s = sup.snapshot();
                s.state == EngineState::Running
                    && s.pid.is_some()
                    && s.memory.private_bytes > 0
                    && s.memory.working_set_bytes > 0
            }),
            "supervisor did not sample live process memory: {:?}",
            sup.snapshot()
        );

        let child_pid = sup.snapshot().pid.expect("running pid");
        let probe_handle =
            aoqi_win32::open_process_by_pid(child_pid).expect("open child process by pid");
        assert_eq!(
            aoqi_win32::handle_try_wait(probe_handle).expect("try_wait running"),
            None
        );

        // Exercise TrimNow and UpdateLimits while live.
        sup.send(SupervisorCommand::TrimNow);
        sup.send(SupervisorCommand::UpdateLimits {
            soft_mb: 768,
            hard_mb: 1536,
        });
        assert!(
            wait_until(Duration::from_secs(3), || {
                let s = sup.snapshot();
                s.soft_limit_bytes == 768 * MB && s.hard_limit_bytes == 1536 * MB
            }),
            "UpdateLimits did not propagate to snapshot: {:?}",
            sup.snapshot()
        );

        // Verify TelemetryHistory received samples and wrote memory.csv.
        assert!(!history.is_empty());
        assert!(paths.logs_dir.join("memory.csv").exists());

        // Dropping Supervisor must cleanly terminate the child process (zero orphans).
        drop(sup);

        let exited = wait_until(Duration::from_secs(3), || {
            aoqi_win32::handle_try_wait(probe_handle)
                .ok()
                .flatten()
                .is_some()
        });
        aoqi_win32::close_raw_handle(probe_handle);
        assert!(exited, "child process {child_pid} leaked after Supervisor::drop");

        drop(logger);
        history.disable_csv();
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn supervisor_restart_stop_and_merge_engine_telemetry() {
        let root = temp_root("restart_stop");
        let paths = RuntimePaths::from_root(&root);
        let mut settings = AppSettings::default();
        settings.memory.poll_ms = 250;
        settings.memory_csv = false;

        let cmd_exe = std::env::var_os("ComSpec")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe"));

        let spec = LaunchSpec::custom(
            EngineBackendKind::Mock,
            "restart_acc",
            cmd_exe,
            vec!["/C".to_owned(), "ping -n 30 127.0.0.1 >nul".to_owned()],
            root.clone(),
            paths.account_profile_dir("restart_acc"),
        );

        let mut sup = Supervisor::spawn(spec, settings, paths, Logger::in_memory(), None, true);

        assert!(wait_until(Duration::from_secs(5), || {
            let s = sup.snapshot();
            s.state == EngineState::Running && s.pid.is_some() && s.memory.private_bytes > 0
        }));
        let pid1 = sup.snapshot().pid.expect("initial pid");
        let handle1 = aoqi_win32::open_process_by_pid(pid1).expect("open pid1");

        // Merge IPC telemetry and verify OS memory metrics are preserved.
        sup.merge_engine_telemetry(
            29.5,
            30,
            2,
            false,
            Some("Intel UHD".to_owned()),
            Some("Dx12".to_owned()),
            120,
            5,
            4 * MB,
        );
        let merged = sup.snapshot();
        assert!((merged.fps - 29.5).abs() < 1e-4);
        assert_eq!(merged.gpu_adapter_name, "Intel UHD");
        assert_eq!(merged.gpu_backend, "Dx12");
        assert_eq!(merged.cache_hits, 120);
        assert!(merged.memory.private_bytes > 0);

        // Request manual restart: old PID exits and a new PID launches.
        sup.send(SupervisorCommand::Restart);
        assert!(
            wait_until(Duration::from_secs(5), || {
                let s = sup.snapshot();
                s.state == EngineState::Running && s.pid.is_some() && s.pid != Some(pid1)
            }),
            "restart did not launch new process: {:?}",
            sup.snapshot()
        );
        let pid1_exited = wait_until(Duration::from_secs(3), || {
            aoqi_win32::handle_try_wait(handle1).ok().flatten().is_some()
        });
        aoqi_win32::close_raw_handle(handle1);
        assert!(pid1_exited, "previous process {pid1} was not terminated on restart");

        let pid2 = sup.snapshot().pid.expect("restarted pid");
        let handle2 = aoqi_win32::open_process_by_pid(pid2).expect("open pid2");

        // Request Stop: transitions to Stopped with pid=None and terminates pid2.
        sup.send(SupervisorCommand::Stop);
        assert!(
            wait_until(Duration::from_secs(5), || {
                let s = sup.snapshot();
                s.state == EngineState::Stopped && s.pid.is_none()
            }),
            "stop did not transition to Stopped: {:?}",
            sup.snapshot()
        );
        let pid2_exited = wait_until(Duration::from_secs(3), || {
            aoqi_win32::handle_try_wait(handle2).ok().flatten().is_some()
        });
        aoqi_win32::close_raw_handle(handle2);
        assert!(pid2_exited, "restarted process {pid2} leaked after Stop");

        sup.shutdown();
        let _ = fs::remove_dir_all(&root);
    }
}
