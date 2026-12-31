//! Zero-resident-browser Ephemeral Official Login Manager.
//!
//! Spawns the system Microsoft Edge or Google Chrome in a clean isolated
//! `--app` + `--user-data-dir` window with loopback CDP debugging enabled,
//! polls every 600 ms until Baitian / Aoqi session cookies are obtained,
//! immediately terminates the entire browser process tree, and deletes the
//! temporary profile directory so zero browser RAM or disk artifacts remain.

use std::fmt;
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aoqi_protocol::LoginSessionCookie;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::browser::{browser_display_name, detect_system_browser};
use crate::cdp_lite::{fetch_all_cookies, fetch_page_targets, CdpPageTarget};
use crate::cookie_jar::{is_aoqi_cookie_domain, scrub_cookies, CookieJarStore};
use crate::error::AuthError;

/// Default official Aoqi Legend login URL.
pub const DEFAULT_LOGIN_URL: &str = "https://aoqi.100bt.com/play/";

const POLL_INTERVAL: Duration = Duration::from_millis(600);
const SLEEP_SLICE: Duration = Duration::from_millis(50);
const STARTUP_GRACE: Duration = Duration::from_secs(5);
const DEFAULT_LOGIN_TIMEOUT: Duration = Duration::from_secs(600);

static PROFILE_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

/// Lifecycle state of an [`EphemeralLoginSession`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LoginState {
    #[default]
    Idle,
    Launching,
    WaitingUserLogin {
        url: String,
        browser: String,
    },
    Succeeded {
        cookie_count: usize,
    },
    Cancelled,
    Failed(String),
}

impl LoginState {
    /// Returns `true` when the login session has reached a terminal state.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Succeeded { .. } | Self::Cancelled | Self::Failed(_)
        )
    }
}

pub(crate) enum BrowserProcess {
    Detached { raw_handle: isize, pid: u32 },
    Child(Child),
}

impl BrowserProcess {
    fn pid(&self) -> u32 {
        match self {
            Self::Detached { pid, .. } => *pid,
            Self::Child(child) => child.id(),
        }
    }

    fn has_exited(&mut self) -> bool {
        match self {
            Self::Detached { raw_handle, .. } => {
                matches!(aoqi_win32::handle_try_wait(*raw_handle), Ok(Some(_)))
            }
            Self::Child(child) => matches!(child.try_wait(), Ok(Some(_))),
        }
    }

    /// Terminates the entire browser process tree and closes owned OS handles.
    fn terminate_tree_and_close(mut self) {
        let pid = self.pid();
        if pid != 0 {
            let _ = aoqi_win32::terminate_process_tree(pid, 0);
        }

        match &mut self {
            Self::Detached { raw_handle, .. } => {
                if *raw_handle != 0 && *raw_handle != -1 {
                    let _ = aoqi_win32::handle_terminate(*raw_handle, 0);
                    // Briefly wait so child processes release locks on the temp profile dir.
                    let deadline = Instant::now() + Duration::from_millis(500);
                    while Instant::now() < deadline {
                        match aoqi_win32::handle_try_wait(*raw_handle) {
                            Ok(Some(_)) | Err(_) => break,
                            Ok(None) => thread::sleep(Duration::from_millis(25)),
                        }
                    }
                    aoqi_win32::close_raw_handle(*raw_handle);
                    *raw_handle = 0;
                }
            }
            Self::Child(child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

struct SessionShared {
    state: Mutex<LoginState>,
    captured: Mutex<Option<Vec<LoginSessionCookie>>>,
    process: Mutex<Option<BrowserProcess>>,
    cancelled: AtomicBool,
    profile_dir: PathBuf,
    port: u16,
}

impl SessionShared {
    fn set_state(&self, next: LoginState) {
        if let Ok(mut guard) = self.state.lock() {
            *guard = next;
        }
    }

    fn set_state_if_non_terminal(&self, next: LoginState) {
        if let Ok(mut guard) = self.state.lock() {
            if !guard.is_terminal() {
                *guard = next;
            }
        }
    }

    fn process_has_exited(&self) -> bool {
        let Ok(mut guard) = self.process.lock() else {
            return false;
        };
        match guard.as_mut() {
            Some(proc_handle) => proc_handle.has_exited(),
            None => true,
        }
    }

    /// Idempotently kills the browser process tree, closes handles, and removes
    /// the ephemeral profile directory.
    fn terminate_and_cleanup(&self) {
        let proc_to_kill = self.process.lock().ok().and_then(|mut guard| guard.take());
        if let Some(proc_handle) = proc_to_kill {
            proc_handle.terminate_tree_and_close();
        }
        remove_dir_with_retries(&self.profile_dir);
    }
}

/// Manages a short-lived, isolated system browser window strictly for official login.
///
/// As soon as Baitian / Aoqi session cookies are captured—or on [`Self::cancel`]
/// or [`Drop`]—the entire browser process tree is immediately terminated and its
/// ephemeral profile directory is deleted.
pub struct EphemeralLoginSession {
    shared: Arc<SessionShared>,
    poll_thread: Option<JoinHandle<()>>,
}

impl fmt::Debug for EphemeralLoginSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state();
        let captured_count = self
            .shared
            .captured
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(Vec::len))
            .unwrap_or(0);
        f.debug_struct("EphemeralLoginSession")
            .field("state", &state)
            .field("port", &self.shared.port)
            .field("profile_dir", &self.shared.profile_dir)
            .field("captured_cookie_count", &captured_count)
            .finish()
    }
}

impl EphemeralLoginSession {
    /// Launches an ephemeral system Edge/Chrome window for `login_url` and begins
    /// polling its loopback CDP endpoint for Aoqi / Baitian session cookies.
    pub fn start(
        login_url: &str,
        preferred_browser: Option<&str>,
        temp_root: &Path,
    ) -> Result<Self, AuthError> {
        let parsed_url = validate_login_url(login_url)?;
        let browser_path =
            detect_system_browser(preferred_browser).ok_or(AuthError::NoBrowserFound)?;
        let browser_label = browser_display_name(&browser_path);

        let port = pick_free_loopback_port()?;
        let profile_dir = create_ephemeral_profile_dir(temp_root)?;

        let args = build_browser_args(parsed_url.as_str(), &profile_dir, port);
        let browser_proc = match spawn_ephemeral_browser(&browser_path, &args, &profile_dir) {
            Ok(proc_handle) => proc_handle,
            Err(err) => {
                remove_dir_with_retries(&profile_dir);
                return Err(AuthError::Io(err));
            }
        };

        Ok(Self::start_with_parts(
            parsed_url.as_str().to_owned(),
            browser_label,
            port,
            profile_dir,
            browser_proc,
            POLL_INTERVAL,
            DEFAULT_LOGIN_TIMEOUT,
        ))
    }

    /// Internal constructor used by both production [`Self::start`] and deterministic
    /// loopback mock-CDP tests.
    pub(crate) fn start_with_parts(
        login_url: String,
        browser_label: String,
        port: u16,
        profile_dir: PathBuf,
        browser_proc: BrowserProcess,
        poll_interval: Duration,
        timeout: Duration,
    ) -> Self {
        let started_on_play = is_aoqi_play_url(&login_url);
        let shared = Arc::new(SessionShared {
            state: Mutex::new(LoginState::Launching),
            captured: Mutex::new(None),
            process: Mutex::new(Some(browser_proc)),
            cancelled: AtomicBool::new(false),
            profile_dir,
            port,
        });

        shared.set_state(LoginState::WaitingUserLogin {
            url: login_url,
            browser: browser_label,
        });

        let thread_shared = Arc::clone(&shared);
        let poll_thread = thread::Builder::new()
            .name("aoqi-auth-cdp-poller".to_owned())
            .spawn(move || {
                run_cdp_poll_loop(thread_shared, started_on_play, poll_interval, timeout);
            })
            .ok();

        if poll_thread.is_none() {
            shared.terminate_and_cleanup();
            shared.set_state(LoginState::Failed(
                "failed to spawn CDP polling thread".to_owned(),
            ));
        }

        Self {
            shared,
            poll_thread,
        }
    }

    /// Returns a snapshot of the current [`LoginState`].
    pub fn state(&self) -> LoginState {
        self.shared
            .state
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| LoginState::Failed("session state lock poisoned".to_owned()))
    }

    /// Takes the captured `.100bt.com` / `.9aoqi.com` cookies once login has succeeded.
    ///
    /// Subsequent calls return `None`.
    pub fn take_captured_cookies(&self) -> Option<Vec<LoginSessionCookie>> {
        self.shared
            .captured
            .lock()
            .ok()
            .and_then(|mut guard| guard.take())
    }

    /// Cancels the login session, immediately terminates the ephemeral browser
    /// process tree, and deletes the temporary profile directory.
    pub fn cancel(&mut self) {
        self.shared.cancelled.store(true, Ordering::SeqCst);
        self.shared.terminate_and_cleanup();
        if let Some(handle) = self.poll_thread.take() {
            let _ = handle.join();
        }
        remove_dir_with_retries(&self.shared.profile_dir);
        self.shared.set_state_if_non_terminal(LoginState::Cancelled);
    }
}

impl Drop for EphemeralLoginSession {
    fn drop(&mut self) {
        self.shared.cancelled.store(true, Ordering::SeqCst);
        self.shared.terminate_and_cleanup();
        if let Some(handle) = self.poll_thread.take() {
            let _ = handle.join();
        }
        remove_dir_with_retries(&self.shared.profile_dir);
        if let Ok(mut guard) = self.shared.captured.lock() {
            if let Some(mut cookies) = guard.take() {
                scrub_cookies(&mut cookies);
            }
        }
    }
}

pub(crate) fn validate_login_url(raw: &str) -> Result<Url, AuthError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AuthError::InvalidUrl("login URL must not be empty".to_owned()));
    }
    let mut parsed = Url::parse(trimmed)
        .map_err(|err| AuthError::InvalidUrl(format!("malformed URL: {err}")))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(AuthError::InvalidUrl(format!(
                "unsupported URL scheme '{other}'"
            )));
        }
    }
    if parsed.host_str().is_none() {
        return Err(AuthError::InvalidUrl("URL is missing a host".to_owned()));
    }
    // Official Flash SWF passes `http://account.100bt.com/game/auth/login.html?...&action=startgame`,
    // which causes Baitian's login page to embed an obsolete Flash object ("Adobe Flash Player 已不再受支持").
    // Rewriting `action=startgame` -> `action=login` and upgrading to HTTPS renders the modern HTML5 login page.
    if parsed
        .host_str()
        .is_some_and(|h| h.eq_ignore_ascii_case("account.100bt.com"))
        && parsed.path().to_ascii_lowercase().contains("/game/auth/login")
    {
        let _ = parsed.set_scheme("https");
        let pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .map(|(k, v)| {
                if k == "action" && v.eq_ignore_ascii_case("startgame") {
                    (k.into_owned(), "login".to_owned())
                } else {
                    (k.into_owned(), v.into_owned())
                }
            })
            .collect();
        let has_action = pairs.iter().any(|(k, _)| k == "action");
        {
            let mut qp = parsed.query_pairs_mut();
            qp.clear();
            for (k, v) in pairs {
                qp.append_pair(&k, &v);
            }
            if !has_action {
                qp.append_pair("action", "login");
            }
        }
    }
    Ok(parsed)
}

fn pick_free_loopback_port() -> Result<u16, AuthError> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

pub(crate) fn create_ephemeral_profile_dir(temp_root: &Path) -> Result<PathBuf, AuthError> {
    fs::create_dir_all(temp_root)?;
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let seq = PROFILE_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir_name = format!("aoqi-login-{}-{millis}-{seq}", std::process::id());
    let profile_dir = temp_root.join(dir_name);
    fs::create_dir(&profile_dir)?;
    Ok(profile_dir)
}

fn build_browser_args(login_url: &str, profile_dir: &Path, port: u16) -> Vec<String> {
    vec![
        format!("--app={login_url}"),
        format!("--user-data-dir={}", profile_dir.display()),
        format!("--remote-debugging-port={port}"),
        "--remote-allow-origins=*".to_owned(),
        "--window-size=980,680".to_owned(),
        "--no-first-run".to_owned(),
        "--no-default-browser-check".to_owned(),
        "--disable-extensions".to_owned(),
        "--no-sandbox".to_owned(),
    ]
}

fn spawn_ephemeral_browser(
    browser_path: &Path,
    args: &[String],
    cwd: &Path,
) -> std::io::Result<BrowserProcess> {
    match aoqi_win32::shell_execute_detached(browser_path.as_os_str(), args, cwd) {
        Ok(raw_handle) => {
            let pid = aoqi_win32::handle_process_id(raw_handle);
            Ok(BrowserProcess::Detached { raw_handle, pid })
        }
        Err(_) => {
            let child = Command::new(browser_path)
                .args(args)
                .current_dir(cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            Ok(BrowserProcess::Child(child))
        }
    }
}

fn run_cdp_poll_loop(
    shared: Arc<SessionShared>,
    started_on_play: bool,
    poll_interval: Duration,
    timeout: Duration,
) {
    let started_at = Instant::now();
    let mut ever_connected = false;

    loop {
        if shared.cancelled.load(Ordering::SeqCst) {
            shared.terminate_and_cleanup();
            shared.set_state_if_non_terminal(LoginState::Cancelled);
            return;
        }

        if started_at.elapsed() >= timeout {
            shared.terminate_and_cleanup();
            shared.set_state_if_non_terminal(LoginState::Failed(
                AuthError::Timeout.to_string(),
            ));
            return;
        }

        match fetch_page_targets(shared.port) {
            Ok(targets) if !targets.is_empty() => {
                ever_connected = true;
                if let Some(captured) = try_capture_from_targets(&targets, started_on_play) {
                    let cookie_count = captured.len();
                    // Kill browser tree and delete temp profile BEFORE signaling Succeeded.
                    shared.terminate_and_cleanup();
                    if let Ok(mut guard) = shared.captured.lock() {
                        *guard = Some(captured);
                    }
                    shared.set_state(LoginState::Succeeded { cookie_count });
                    return;
                }
            }
            Ok(_) | Err(_) => {
                // If the browser process has already exited (user closed window), finish cleanly.
                let grace_elapsed = started_at.elapsed() >= STARTUP_GRACE;
                if shared.process_has_exited() && (ever_connected || grace_elapsed) {
                    shared.terminate_and_cleanup();
                    shared.set_state_if_non_terminal(LoginState::Cancelled);
                    return;
                }
            }
        }

        if sleep_interruptible(poll_interval, &shared.cancelled) {
            shared.terminate_and_cleanup();
            shared.set_state_if_non_terminal(LoginState::Cancelled);
            return;
        }
    }
}

fn try_capture_from_targets(
    targets: &[CdpPageTarget],
    started_on_play: bool,
) -> Option<Vec<LoginSessionCookie>> {
    let target = select_preferred_target(targets)?;
    let raw_cookies = fetch_all_cookies(&target.ws_url).unwrap_or_default();

    let mut jar = CookieJarStore::new();
    for cookie in raw_cookies {
        if is_aoqi_cookie_domain(&cookie.domain) {
            jar.set_cookie(cookie);
        }
    }
    for t in targets {
        for cookie in CookieJarStore::parse_cookies_from_callback_url(&t.url) {
            if is_aoqi_cookie_domain(&cookie.domain) {
                jar.set_cookie(cookie);
            }
        }
    }

    let has_primary_session = has_primary_login_cookie(&jar);
    let any_target_on_play = targets.iter().any(|t| is_aoqi_play_url(&t.url));
    let returned_to_play =
        any_target_on_play && !jar.is_empty() && (!started_on_play || jar.has_baitian_session());

    if has_primary_session || returned_to_play {
        Some(jar.all_cookies().to_vec())
    } else {
        None
    }
}

fn select_preferred_target(targets: &[CdpPageTarget]) -> Option<&CdpPageTarget> {
    targets
        .iter()
        .find(|t| is_aoqi_play_url(&t.url))
        .or_else(|| {
            targets.iter().find(|t| {
                let lower = t.url.to_ascii_lowercase();
                lower.contains("100bt.com") || lower.contains("9aoqi.com")
            })
        })
        .or_else(|| targets.first())
}

pub(crate) fn has_primary_login_cookie(jar: &CookieJarStore) -> bool {
    let has_non_empty = |name: &str| {
        jar.get_cookie(name)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
    };
    has_non_empty("game_auth_sid")
        || has_non_empty("btst_f_sessionstr")
        || has_non_empty("aq_qq_login_sid")
}

pub(crate) fn is_aoqi_play_url(raw_url: &str) -> bool {
    let Ok(parsed) = Url::parse(raw_url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if !host.eq_ignore_ascii_case("aoqi.100bt.com") {
        return false;
    }
    let path = parsed.path().to_ascii_lowercase();
    path == "/play" || path.starts_with("/play/") || path == "/h5" || path.starts_with("/h5/")
}

/// Sleeps for `total`, waking early and returning `true` if `cancelled` is set.
fn sleep_interruptible(total: Duration, cancelled: &AtomicBool) -> bool {
    let deadline = Instant::now() + total;
    while Instant::now() < deadline {
        if cancelled.load(Ordering::SeqCst) {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        thread::sleep(remaining.min(SLEEP_SLICE));
    }
    cancelled.load(Ordering::SeqCst)
}

/// Best-effort recursive removal with short retries for post-termination file locks.
pub(crate) fn remove_dir_with_retries(dir: &Path) {
    if !dir.exists() {
        return;
    }
    for attempt in 0..10 {
        match fs::remove_dir_all(dir) {
            Ok(()) => return,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => {
                if attempt < 9 {
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn new_test_child_process(child: Child) -> BrowserProcess {
    BrowserProcess::Child(child)
}
