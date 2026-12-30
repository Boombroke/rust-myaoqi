//! Pure-Rust, Ruffle-independent ExternalInterface host emulator for Aoqi Legend.
//!
//! Reimplements the browser host contract from official `play.html` and `aoqi.js`
//! (URL/page queries, live cookie jar, native Rust `LoaderIndexedDB` replacement
//! backed by [`aoqi_cache::AssetCache`], web/QQ login handoff, overlay dialogs,
//! capability flags, and telemetry stubs) so `aoqi-engine` only needs a thin
//! adapter between `ruffle_core::external::Value` and [`HostValue`].

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use aoqi_cache::AssetCache;
use aoqi_protocol::{ExternalInterfaceLogEntry, LoginSessionCookie};
use aoqi_telemetry::{redact_sensitive, unix_millis, Logger};
use url::Url;

/// Official Aoqi Legend Flash host page URL.
pub const DEFAULT_PAGE_URL: &str = "http://aoqi.100bt.com/play/play.html";

/// Official Aoqi Legend Flash asset base URL (matches `URL.basePath` in `aoqi.js`).
pub const DEFAULT_BASE_URL: &str = "http://aoqi.100bt.com/play/";

/// Maximum number of recent ExternalInterface calls kept for UI Diagnostics.
pub const EXTERNAL_INTERFACE_LOG_CAP: usize = 120;

const DEFAULT_VBOX_URL: &str = "http://v.100bt.com/video/gamevdo/aoqi/list.html";
const DEFAULT_HELP_URL: &str = "http://www.9aoqi.com/help/quickstart.html";
const DEFAULT_PAY_URL: &str = "https://pay.100bt.com/";
const DEFAULT_PAGE_TITLE: &str = "奥奇传说-多精灵,多精彩";
const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

const MAX_LOG_SUMMARY_CHARS: usize = 180;

/// Ruffle-independent value representation matching `ruffle_core::external::Value`.
#[derive(Debug, Clone, PartialEq)]
pub enum HostValue {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    List(Vec<HostValue>),
    Object(BTreeMap<String, HostValue>),
}

impl HostValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(n) => Some(*n),
            Self::String(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        self.as_f64().and_then(|n| {
            if n.is_finite() {
                Some(n as i64)
            } else {
                None
            }
        })
    }

    pub fn as_list(&self) -> Option<&[HostValue]> {
        match self {
            Self::List(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&BTreeMap<String, HostValue>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }

    pub fn is_nullish(&self) -> bool {
        matches!(self, Self::Undefined | Self::Null)
    }

    /// JavaScript-like truthiness coercion.
    pub fn to_bool(&self) -> bool {
        match self {
            Self::Undefined | Self::Null => false,
            Self::Bool(b) => *b,
            Self::Number(n) => *n != 0.0 && !n.is_nan(),
            Self::String(s) => !s.is_empty(),
            Self::List(_) | Self::Object(_) => true,
        }
    }

    /// JavaScript-like string coercion for host function parameters.
    pub fn to_string_lossy(&self) -> String {
        match self {
            Self::Undefined | Self::Null => String::new(),
            Self::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
            Self::Number(n) => format_number(*n),
            Self::String(s) => s.clone(),
            Self::List(_) | Self::Object(_) => self.to_json().to_string(),
        }
    }

    /// Converts this value into a `serde_json::Value`.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Self::Undefined | Self::Null => serde_json::Value::Null,
            Self::Bool(b) => serde_json::Value::Bool(*b),
            Self::Number(n) => serde_json::Number::from_f64(*n)
                .map(serde_json::Value::Number)
                .unwrap_or(serde_json::Value::Null),
            Self::String(s) => serde_json::Value::String(s.clone()),
            Self::List(items) => {
                serde_json::Value::Array(items.iter().map(Self::to_json).collect())
            }
            Self::Object(map) => {
                let mut out = serde_json::Map::with_capacity(map.len());
                for (k, v) in map {
                    out.insert(k.clone(), v.to_json());
                }
                serde_json::Value::Object(out)
            }
        }
    }

    /// Constructs a `HostValue` from a `serde_json::Value`.
    pub fn from_json(value: &serde_json::Value) -> Self {
        match value {
            serde_json::Value::Null => Self::Null,
            serde_json::Value::Bool(b) => Self::Bool(*b),
            serde_json::Value::Number(n) => Self::Number(n.as_f64().unwrap_or(0.0)),
            serde_json::Value::String(s) => Self::String(s.clone()),
            serde_json::Value::Array(arr) => Self::List(arr.iter().map(Self::from_json).collect()),
            serde_json::Value::Object(map) => {
                let mut out = BTreeMap::new();
                for (k, v) in map {
                    out.insert(k.clone(), Self::from_json(v));
                }
                Self::Object(out)
            }
        }
    }

    /// Compact human-readable summary for diagnostic logs (truncated cleanly).
    pub fn summary(&self) -> String {
        match self {
            Self::Undefined => "undefined".to_owned(),
            Self::Null => "null".to_owned(),
            Self::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
            Self::Number(n) => format_number(*n),
            Self::String(s) => {
                if s.chars().count() > 120 {
                    format!(
                        "\"{}…\" ({} chars)",
                        truncate_chars(s, 80),
                        s.chars().count()
                    )
                } else {
                    format!("\"{s}\"")
                }
            }
            Self::List(items) => {
                let rendered: Vec<String> = items.iter().take(6).map(Self::summary).collect();
                if items.len() > 6 {
                    format!("[{}, … ({} items)]", rendered.join(", "), items.len())
                } else {
                    format!("[{}]", rendered.join(", "))
                }
            }
            Self::Object(map) => {
                let rendered: Vec<String> = map
                    .iter()
                    .take(6)
                    .map(|(k, v)| format!("{k}: {}", v.summary()))
                    .collect();
                if map.len() > 6 {
                    format!("{{{}, … ({} keys)}}", rendered.join(", "), map.len())
                } else {
                    format!("{{{}}}", rendered.join(", "))
                }
            }
        }
    }
}

impl From<bool> for HostValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<f64> for HostValue {
    fn from(v: f64) -> Self {
        Self::Number(v)
    }
}

impl From<i32> for HostValue {
    fn from(v: i32) -> Self {
        Self::Number(f64::from(v))
    }
}

impl From<i64> for HostValue {
    fn from(v: i64) -> Self {
        Self::Number(v as f64)
    }
}

impl From<String> for HostValue {
    fn from(v: String) -> Self {
        Self::String(v)
    }
}

impl From<&str> for HostValue {
    fn from(v: &str) -> Self {
        Self::String(v.to_owned())
    }
}

impl From<Vec<HostValue>> for HostValue {
    fn from(v: Vec<HostValue>) -> Self {
        Self::List(v)
    }
}

impl From<BTreeMap<String, HostValue>> for HostValue {
    fn from(v: BTreeMap<String, HostValue>) -> Self {
        Self::Object(v)
    }
}

impl From<serde_json::Value> for HostValue {
    fn from(v: serde_json::Value) -> Self {
        Self::from_json(&v)
    }
}

/// Asynchronous host side effects queued by SWF ExternalInterface calls or cookie syncs.
#[derive(Debug, Clone, PartialEq)]
pub enum HostAction {
    /// Invoke a registered ActionScript ExternalInterface callback on the movie
    /// (e.g., `indexedDBInitFinallyCallback`, `indexedDBLoadCallback`, `callASFromJS`,
    /// `onAccountSupportClosed`).
    InvokeAsCallback {
        name: String,
        args: Vec<HostValue>,
    },
    /// Open an authenticated web/QQ login flow (`showWebLogin` or `navToQQLogin`).
    OpenWebLogin {
        url: String,
        kind: String,
    },
    /// Open an external overlay panel (`showAccountSupport`, `showUrlInGame`,
    /// `showPayDialog`, `showVBox`, `showBattleByInnerHtml`).
    OpenExternalOverlay {
        url: String,
        kind: String,
    },
    /// Close the active overlay panel (`closeAccountSupport`, `closeUrlInGame`, `closeVBox`).
    CloseOverlay,
}

#[derive(Debug)]
struct HostBridgeState {
    closed_movie: Arc<std::sync::atomic::AtomicBool>,
    page_url: String,
    base_url: String,
    referrer: String,
    cookies: HashMap<String, String>,
    yidun_login_token: String,
    yidun_register_token: String,
    need_show_add_fav: bool,
    last_notified_qq_sid: Option<String>,
    recent_calls: VecDeque<ExternalInterfaceLogEntry>,
    actions: VecDeque<HostAction>,
}

#[derive(Debug)]
struct HostBridgeInner {
    cache: AssetCache,
    logger: Logger,
    state: Mutex<HostBridgeState>,
}

/// Thread-safe, cloneable host bridge emulating Aoqi's `play.html` / `aoqi.js` environment.
#[derive(Clone, Debug)]
pub struct AoqiHostBridge {
    inner: Arc<HostBridgeInner>,
}

impl AoqiHostBridge {
    /// Creates a new bridge with the default Aoqi play page and base URLs.
    pub fn new(cache: AssetCache, logger: Logger) -> Self {
        Self::with_urls(DEFAULT_PAGE_URL, DEFAULT_BASE_URL, cache, logger)
    }

    /// Creates a new bridge with explicit page and asset base URLs.
    pub fn with_urls(
        page_url: impl Into<String>,
        base_url: impl Into<String>,
        cache: AssetCache,
        logger: Logger,
    ) -> Self {
        Self {
            inner: Arc::new(HostBridgeInner {
                cache,
                logger,
                state: Mutex::new(HostBridgeState {
                    closed_movie: Default::default(),
                    page_url: page_url.into(),
                    base_url: base_url.into(),
                    referrer: String::new(),
                    cookies: HashMap::new(),
                    yidun_login_token: String::new(),
                    yidun_register_token: String::new(),
                    need_show_add_fav: false,
                    last_notified_qq_sid: None,
                    recent_calls: VecDeque::with_capacity(EXTERNAL_INTERFACE_LOG_CAP),
                    actions: VecDeque::new(),
                }),
            }),
        }
    }

    /// Give each movie its own flag so an old fetch cannot affect a reloaded game.
    pub fn begin_movie(&self) -> Arc<std::sync::atomic::AtomicBool> {
        let mut state = self.lock_state();
        state.closed_movie = Arc::default();
        state.closed_movie.clone()
    }

    pub fn closed_movie_loaded(&self) -> bool {
        self.lock_state().closed_movie.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Returns a cloned handle to the backing [`AssetCache`].
    pub fn cache(&self) -> AssetCache {
        self.inner.cache.clone()
    }

    /// Returns a cloned handle to the backing [`Logger`].
    pub fn logger(&self) -> Logger {
        self.inner.logger.clone()
    }

    /// Returns the currently emulated host page URL.
    pub fn page_url(&self) -> String {
        self.lock_state().page_url.clone()
    }

    /// Returns the configured base asset URL used by `LoaderIndexedDB`.
    pub fn base_url(&self) -> String {
        self.lock_state().base_url.clone()
    }

    /// Updates the emulated host page URL (e.g., to pass query parameters or hash fragments).
    pub fn set_page_url(&self, page_url: impl Into<String>) {
        self.lock_state().page_url = page_url.into();
    }

    /// Sets the emulated `document.referrer`.
    pub fn set_referrer(&self, referrer: impl Into<String>) {
        self.lock_state().referrer = referrer.into();
    }

    /// Looks up a single cookie from the live cookie jar.
    pub fn get_cookie(&self, name: &str) -> Option<String> {
        self.lock_state().cookies.get(name).cloned()
    }

    /// Inserts or updates a single cookie in the live cookie jar.
    pub fn set_cookie(&self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into();
        if !name.is_empty() {
            self.lock_state().cookies.insert(name, value.into());
        }
    }

    /// Removes a cookie from the live cookie jar.
    pub fn remove_cookie(&self, name: &str) {
        let mut state = self.lock_state();
        state.cookies.remove(name);
        if name == "aq_qq_login_sid" {
            state.last_notified_qq_sid = None;
        }
    }

    /// Returns a deterministic snapshot of all live cookies.
    pub fn cookies_snapshot(&self) -> BTreeMap<String, String> {
        let state = self.lock_state();
        state
            .cookies
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// Builds an HTTP `Cookie` request header from the live cookie jar.
    pub fn cookie_header(&self) -> Option<String> {
        let state = self.lock_state();
        if state.cookies.is_empty() {
            return None;
        }
        let mut pairs: Vec<(&String, &String)> = state.cookies.iter().collect();
        pairs.sort_by(|a, b| a.0.cmp(b.0));
        let header = pairs
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        Some(header)
    }

    /// Synchronizes browser/webview login session cookies into the bridge.
    ///
    /// Mirrors `checkCooie()` in `aoqi.js`: if a non-empty `aq_qq_login_sid`
    /// cookie (other than `"empty"`) arrives, enqueues
    /// `HostAction::InvokeAsCallback { name: "callASFromJS", args: ["QQLogin#<sid>"] }`.
    pub fn sync_cookies(&self, cookies: &[LoginSessionCookie]) {
        let mut qq_sid_to_notify: Option<String> = None;
        {
            let mut state = self.lock_state();
            for cookie in cookies {
                if cookie.name.is_empty() {
                    continue;
                }
                state
                    .cookies
                    .insert(cookie.name.clone(), cookie.value.clone());
                if cookie.name == "aq_qq_login_sid" {
                    let val = cookie.value.trim();
                    if !val.is_empty() && val != "empty" {
                        if state.last_notified_qq_sid.as_deref() != Some(val) {
                            state.last_notified_qq_sid = Some(val.to_owned());
                            qq_sid_to_notify = Some(val.to_owned());
                        }
                    } else {
                        state.last_notified_qq_sid = None;
                    }
                }
            }
            if let Some(ref sid) = qq_sid_to_notify {
                state.actions.push_back(HostAction::InvokeAsCallback {
                    name: "callASFromJS".to_owned(),
                    args: vec![HostValue::String(format!("QQLogin#{sid}"))],
                });
            }
        }

        self.inner.logger.log_src(
            aoqi_telemetry::LogLevel::Info,
            "host_bridge",
            format!("synced {} login cookies", cookies.len()),
        );
        if qq_sid_to_notify.is_some() {
            self.inner.logger.log_src(
                aoqi_telemetry::LogLevel::Info,
                "host_bridge",
                "detected aq_qq_login_sid cookie; queued callASFromJS(QQLogin#<redacted>)",
            );
        }
    }

    /// Drains all pending [`HostAction`]s in FIFO order.
    pub fn drain_actions(&self) -> Vec<HostAction> {
        self.lock_state().actions.drain(..).collect()
    }

    /// Returns up to the last [`EXTERNAL_INTERFACE_LOG_CAP`] ExternalInterface calls.
    pub fn recent_calls(&self) -> Vec<ExternalInterfaceLogEntry> {
        self.lock_state().recent_calls.iter().cloned().collect()
    }

    /// Dispatches an ActionScript `ExternalInterface.call(name, ...args)` invocation.
    pub fn call(&self, name: &str, args: &[HostValue]) -> HostValue {
        let trimmed = name.trim();
        let (result, handled) = self.dispatch(trimmed, args);

        let args_summary = summarize_call_args(trimmed, args);
        let result_summary = summarize_call_result(trimmed, args, &result);
        let entry = ExternalInterfaceLogEntry {
            timestamp_ms: unix_millis(),
            method: trimmed.to_owned(),
            args_summary,
            result_summary,
            handled,
        };

        {
            let mut state = self.lock_state();
            if state.recent_calls.len() >= EXTERNAL_INTERFACE_LOG_CAP {
                state.recent_calls.pop_front();
            }
            state.recent_calls.push_back(entry);
        }

        if !handled {
            self.inner.logger.log_src(
                aoqi_telemetry::LogLevel::Debug,
                "host_bridge",
                format!("unhandled ExternalInterface call: {trimmed}"),
            );
        }

        result
    }

    fn dispatch(&self, name: &str, args: &[HostValue]) -> (HostValue, bool) {
        // 1. Handle direct browser property lookups & `eval` expressions first.
        match name {
            "window.location.href"
            | "document.location.href"
            | "location.href"
            | "window.location.href.toString"
            | "document.location.href.toString"
            | "location.href.toString" => {
                return (HostValue::String(self.page_url()), true);
            }
            "window.location.host" | "document.location.host" | "location.host" => {
                return (HostValue::String(self.host_from_page_url()), true);
            }
            "window.location.hostname" | "document.location.hostname" | "location.hostname" => {
                return (HostValue::String(self.hostname_from_page_url()), true);
            }
            "window.location.protocol" | "document.location.protocol" | "location.protocol" => {
                return (HostValue::String(self.protocol_from_page_url()), true);
            }
            "window.location.search" | "document.location.search" | "location.search" => {
                return (HostValue::String(self.search_from_page_url()), true);
            }
            "window.location.hash" | "document.location.hash" | "location.hash" => {
                return (HostValue::String(self.hash_from_page_url()), true);
            }
            "window.location.pathname" | "document.location.pathname" | "location.pathname" => {
                return (HostValue::String(self.pathname_from_page_url()), true);
            }
            "document.referrer" => {
                return (HostValue::String(self.lock_state().referrer.clone()), true);
            }
            "document.cookie" => {
                return (
                    HostValue::String(self.cookie_header().unwrap_or_default()),
                    true,
                );
            }
            "document.title" => {
                return (HostValue::String(DEFAULT_PAGE_TITLE.to_owned()), true);
            }
            "window.navigator.userAgent"
            | "navigator.userAgent"
            | "window.navigator.userAgent.toString"
            | "navigator.userAgent.toString" => {
                return (HostValue::String(DEFAULT_USER_AGENT.to_owned()), true);
            }
            "eval" => {
                return self.handle_eval(args);
            }
            _ => {}
        }

        // 2. Support inline anonymous JS wrappers commonly emitted by AS3:
        //    e.g. `function(){return window.location.href;}`
        if name.starts_with("function") {
            if let Some(val) = self.handle_inline_js_expr(name) {
                return (val, true);
            }
        }

        // 3. Normalize optional `window.` prefix for named host functions
        //    (e.g. `window.showAccountSupport`, `window.closeAccountSupport`).
        let method = name.strip_prefix("window.").unwrap_or(name);

        match method {
            // --- URL & Page Info ---
            "getHref" => (HostValue::String(self.page_url()), true),
            "getHost" => (HostValue::String(self.host_from_page_url()), true),
            "getProtocol" => (HostValue::String(self.protocol_from_page_url()), true),
            "getRef" => (HostValue::String(self.get_ref_string()), true),
            "getFrom" => (HostValue::String(self.get_from_string()), true),
            "getSN" => {
                let ref_str = self.get_ref_string();
                (HostValue::String(extract_js_domain(&ref_str)), true)
            }
            "getUrlHash" => (HostValue::String(self.hash_from_page_url()), true),
            "getQS" => {
                let key = args
                    .first()
                    .map(HostValue::to_string_lossy)
                    .unwrap_or_default();
                if key.is_empty() {
                    (HostValue::Null, true)
                } else {
                    match self.query_param(&key) {
                        Some(v) => (HostValue::String(v), true),
                        None => (HostValue::Null, true),
                    }
                }
            }
            "getLoginSrc" => {
                let src = self
                    .query_param("loginSrc")
                    .or_else(|| self.query_param("src"))
                    .unwrap_or_default();
                (HostValue::String(src), true)
            }
            "getDomainPrefix" | "startSite" => (HostValue::Null, true),
            "getOS" => (HostValue::String("Win10".to_owned()), true),
            "_encodeURI" => {
                let raw = args
                    .first()
                    .map(HostValue::to_string_lossy)
                    .unwrap_or_default();
                (HostValue::String(urlencoding::encode(&raw).into_owned()), true)
            }

            // --- Cookies ---
            "getCookie" => {
                let key = args
                    .first()
                    .map(HostValue::to_string_lossy)
                    .unwrap_or_default();
                match self.get_cookie(&key) {
                    Some(v) => (HostValue::String(decode_cookie_component(&v)), true),
                    None => (HostValue::Null, true),
                }
            }
            "addCookie" => {
                self.apply_add_cookie(args);
                (HostValue::Undefined, true)
            }
            "delCookie" => {
                if let Some(name_arg) = args.first() {
                    let key = name_arg.to_string_lossy();
                    if !key.is_empty() {
                        self.remove_cookie(&key);
                    }
                }
                (HostValue::Undefined, true)
            }
            "addCookieFromAs" => {
                if let Some(HostValue::List(inner)) = args.first() {
                    self.apply_add_cookie(inner);
                } else {
                    self.apply_add_cookie(args);
                }
                (HostValue::Undefined, true)
            }
            "jsCookie" => (self.handle_js_cookie(args), true),
            "getCookieId" => (
                HostValue::String(
                    self.get_cookie("btst_uuid")
                        .map(|v| decode_cookie_component(&v))
                        .unwrap_or_default(),
                ),
                true,
            ),
            "getSessionId" => (
                HostValue::String(
                    self.get_cookie("btst_f_sessionstr")
                        .map(|v| decode_cookie_component(&v))
                        .unwrap_or_default(),
                ),
                true,
            ),
            "isChrome80CookieIssueUser" => (HostValue::Bool(false), true),
            "checkCooie" => {
                self.check_qq_cookie_and_notify();
                (HostValue::Undefined, true)
            }

            // --- IndexedDB Native Rust Cache Replacement ---
            "indexedDBInit" => {
                self.handle_indexeddb_init(args);
                (HostValue::Undefined, true)
            }
            "indexedDBLoad" => {
                self.handle_indexeddb_load(args);
                (HostValue::Undefined, true)
            }
            "indexedDBStore" => {
                self.handle_indexeddb_store(args);
                (HostValue::Undefined, true)
            }

            // --- Auth & Overlays ---
            "showWebLogin" => {
                let raw_url = args
                    .first()
                    .map(HostValue::to_string_lossy)
                    .unwrap_or_default();
                let url = normalize_web_login_url(&raw_url);
                self.push_action(HostAction::OpenWebLogin {
                    url,
                    kind: "web".to_owned(),
                });
                (HostValue::Undefined, true)
            }
            "navToQQLogin" => {
                let url = args
                    .first()
                    .map(HostValue::to_string_lossy)
                    .unwrap_or_default();
                {
                    let mut state = self.lock_state();
                    state.cookies.remove("aq_qq_login_sid");
                    state.last_notified_qq_sid = None;
                    state.actions.push_back(HostAction::OpenWebLogin {
                        url,
                        kind: "qq".to_owned(),
                    });
                }
                (HostValue::Undefined, true)
            }
            "showAccountSupport" => {
                let url = args
                    .first()
                    .map(HostValue::to_string_lossy)
                    .unwrap_or_default();
                self.push_action(HostAction::OpenExternalOverlay {
                    url,
                    kind: "account_support".to_owned(),
                });
                (HostValue::Undefined, true)
            }
            "closeAccountSupport" => {
                let mut state = self.lock_state();
                state.actions.push_back(HostAction::CloseOverlay);
                state.actions.push_back(HostAction::InvokeAsCallback {
                    name: "onAccountSupportClosed".to_owned(),
                    args: Vec::new(),
                });
                (HostValue::Undefined, true)
            }
            "showUrlInGame" | "showUrlByInnerHtml" => {
                let url = args
                    .first()
                    .map(HostValue::to_string_lossy)
                    .unwrap_or_default();
                self.push_action(HostAction::OpenExternalOverlay {
                    url,
                    kind: "in_game_url".to_owned(),
                });
                (HostValue::Undefined, true)
            }
            "closeUrlInGame" | "clearDiv" | "hideIFrame" => {
                self.push_action(HostAction::CloseOverlay);
                (HostValue::Undefined, true)
            }
            "showVBox" => {
                self.push_action(HostAction::OpenExternalOverlay {
                    url: DEFAULT_VBOX_URL.to_owned(),
                    kind: "vbox".to_owned(),
                });
                (HostValue::Undefined, true)
            }
            "closeVBox" => {
                let mut state = self.lock_state();
                state.actions.push_back(HostAction::CloseOverlay);
                state.actions.push_back(HostAction::InvokeAsCallback {
                    name: "callASFromJS".to_owned(),
                    args: vec![HostValue::String("closeVBox".to_owned())],
                });
                (HostValue::Undefined, true)
            }
            "showPayDialog" => {
                let url = extract_pay_url(args);
                self.push_action(HostAction::OpenExternalOverlay {
                    url,
                    kind: "pay".to_owned(),
                });
                (HostValue::Undefined, true)
            }
            "showBattleByInnerHtml" => {
                let url = args
                    .first()
                    .map(HostValue::to_string_lossy)
                    .unwrap_or_default();
                self.push_action(HostAction::OpenExternalOverlay {
                    url,
                    kind: "h5_battle".to_owned(),
                });
                (HostValue::Undefined, true)
            }
            "loadIFrame" => {
                let url = args
                    .first()
                    .map(HostValue::to_string_lossy)
                    .unwrap_or_default();
                self.push_action(HostAction::OpenExternalOverlay {
                    url,
                    kind: "iframe".to_owned(),
                });
                (HostValue::Undefined, true)
            }
            "showIFrame" | "moveIFrame" => (HostValue::Undefined, true),
            "navToHelp" => {
                self.push_action(HostAction::OpenExternalOverlay {
                    url: DEFAULT_HELP_URL.to_owned(),
                    kind: "help".to_owned(),
                });
                (HostValue::Undefined, true)
            }
            "wenjuan" => {
                let qid = args.first().cloned().unwrap_or(HostValue::Undefined);
                let mut state = self.lock_state();
                state.actions.push_back(HostAction::CloseOverlay);
                state.actions.push_back(HostAction::InvokeAsCallback {
                    name: "afterCloseWenJuan".to_owned(),
                    args: vec![qid],
                });
                (HostValue::Undefined, true)
            }
            "callAS" => {
                self.push_action(HostAction::InvokeAsCallback {
                    name: "callASFromJS".to_owned(),
                    args: args.to_vec(),
                });
                (HostValue::Undefined, true)
            }

            // --- Capabilities & Telemetry Stubs ---
            "canSupportH5Canvas" | "canSupportH5WebAssembly" | "hasUsableFlash" => {
                (HostValue::Bool(true), true)
            }
            "getDeviceInfo" => (
                HostValue::String(
                    r#"{"os":"Win10","browser":"Chrome","client":"RustPura"}"#.to_owned(),
                ),
                true,
            ),
            "sendUserEvent" | "sendEventStatistics" | "sendResourceData" => {
                self.inner.logger.log_src(
                    aoqi_telemetry::LogLevel::Debug,
                    "host_bridge",
                    format!("{method}({})", summarize_call_args(method, args)),
                );
                (HostValue::Undefined, true)
            }
            "addIOErrorLog" | "addHttpReqFailLog" | "addSocketConnectFailLog" => {
                self.inner.logger.log_src(
                    aoqi_telemetry::LogLevel::Warn,
                    "host_bridge",
                    format!("{method}({})", summarize_call_args(method, args)),
                );
                (HostValue::Undefined, true)
            }
            "requestYidunLoginToken" => {
                let mut state = self.lock_state();
                if state.yidun_login_token.is_empty() {
                    state.yidun_login_token = "-1".to_owned();
                }
                (HostValue::Undefined, true)
            }
            "getYidunLoginToken" => (
                HostValue::String(self.lock_state().yidun_login_token.clone()),
                true,
            ),
            "clearYidunLoginToken" => {
                self.lock_state().yidun_login_token.clear();
                (HostValue::Undefined, true)
            }
            "requestYidunRegisterToken" => {
                let mut state = self.lock_state();
                if state.yidun_register_token.is_empty() {
                    state.yidun_register_token = "-1".to_owned();
                }
                (HostValue::Undefined, true)
            }
            // Note: `getYidunResiterToken` matches the official typo in `aoqi.js`.
            "getYidunResiterToken" | "getYidunRegisterToken" => (
                HostValue::String(self.lock_state().yidun_register_token.clone()),
                true,
            ),
            "clearYidunRegisterToken" => {
                self.lock_state().yidun_register_token.clear();
                (HostValue::Undefined, true)
            }
            "addFav" => (HostValue::String("callsuccess".to_owned()), true),
            "setNeedAddFav" => {
                self.lock_state().need_show_add_fav = true;
                (HostValue::Undefined, true)
            }
            "hideLoadLayer" | "setHomePage" => (HostValue::Undefined, true),
            "logout" => {
                {
                    let mut state = self.lock_state();
                    for key in [
                        "btst_f_sessionstr",
                        "btst_uuid",
                        "aq_qq_login_sid",
                        "game_auth_sid",
                        "his_auth_sid",
                        "his_nickname_auth_sid_aoqi",
                        "game_auth_web_login_sid",
                    ] {
                        state.cookies.remove(key);
                    }
                    state.last_notified_qq_sid = None;
                }
                self.inner.logger.log_src(
                    aoqi_telemetry::LogLevel::Info,
                    "host_bridge",
                    "SWF invoked logout(); cleared session cookies",
                );
                (HostValue::Undefined, true)
            }

            _ => (HostValue::Undefined, false),
        }
    }

    fn handle_eval(&self, args: &[HostValue]) -> (HostValue, bool) {
        let expr = args
            .first()
            .map(HostValue::to_string_lossy)
            .unwrap_or_default();
        if let Some(val) = self.handle_inline_js_expr(&expr) {
            return (val, true);
        }
        (HostValue::Null, true)
    }

    fn handle_inline_js_expr(&self, expr: &str) -> Option<HostValue> {
        let clean = expr.trim().trim_end_matches(';').trim();
        if clean.is_empty() {
            return Some(HostValue::Undefined);
        }
        if clean.contains("location.href") {
            return Some(HostValue::String(self.page_url()));
        }
        if clean.contains("location.hostname") {
            return Some(HostValue::String(self.hostname_from_page_url()));
        }
        if clean.contains("location.host") {
            return Some(HostValue::String(self.host_from_page_url()));
        }
        if clean.contains("location.protocol") {
            return Some(HostValue::String(self.protocol_from_page_url()));
        }
        if clean.contains("location.search") {
            return Some(HostValue::String(self.search_from_page_url()));
        }
        if clean.contains("location.hash") {
            return Some(HostValue::String(self.hash_from_page_url()));
        }
        if clean.contains("location.pathname") {
            return Some(HostValue::String(self.pathname_from_page_url()));
        }
        if clean.contains("document.referrer") {
            return Some(HostValue::String(self.lock_state().referrer.clone()));
        }
        if clean.contains("document.cookie") {
            return Some(HostValue::String(self.cookie_header().unwrap_or_default()));
        }
        if clean.contains("navigator.userAgent") {
            return Some(HostValue::String(DEFAULT_USER_AGENT.to_owned()));
        }
        if clean.contains("document.title") {
            return Some(HostValue::String(DEFAULT_PAGE_TITLE.to_owned()));
        }
        None
    }

    fn apply_add_cookie(&self, args: &[HostValue]) {
        let Some(name_arg) = args.first() else {
            return;
        };
        let name = name_arg.to_string_lossy();
        if name.is_empty() {
            return;
        }
        let value = args
            .get(1)
            .map(HostValue::to_string_lossy)
            .unwrap_or_default();
        let expires_ms = args.get(2).and_then(HostValue::as_f64).unwrap_or(0.0);

        let mut state = self.lock_state();
        if expires_ms < 0.0 {
            state.cookies.remove(&name);
            if name == "aq_qq_login_sid" {
                state.last_notified_qq_sid = None;
            }
        } else {
            if name == "aq_qq_login_sid" && (value.is_empty() || value == "empty") {
                state.last_notified_qq_sid = None;
            }
            let encoded = urlencoding::encode(&value).into_owned();
            state.cookies.insert(name, encoded);
        }
    }

    fn handle_js_cookie(&self, args: &[HostValue]) -> HostValue {
        let key = args
            .first()
            .map(HostValue::to_string_lossy)
            .unwrap_or_default();
        if key.is_empty() {
            return HostValue::String(String::new());
        }
        if args.len() >= 2 && !matches!(args[1], HostValue::Object(_)) {
            if args[1].is_nullish() {
                self.remove_cookie(&key);
                return HostValue::String(format!("{key}="));
            }
            let val = args[1].to_string_lossy();
            let raw_opt = matches!(
                args.get(2),
                Some(HostValue::Object(map)) if map.get("raw").is_some_and(HostValue::to_bool)
            );
            let stored = if raw_opt {
                val.clone()
            } else {
                urlencoding::encode(&val).into_owned()
            };
            self.set_cookie(key.clone(), stored.clone());
            return HostValue::String(format!("{key}={stored}"));
        }
        HostValue::String(
            self.get_cookie(&key)
                .map(|v| decode_cookie_component(&v))
                .unwrap_or_default(),
        )
    }

    fn check_qq_cookie_and_notify(&self) {
        let mut state = self.lock_state();
        if let Some(sid) = state.cookies.get("aq_qq_login_sid").cloned() {
            let trimmed = sid.trim();
            if !trimmed.is_empty()
                && trimmed != "empty"
                && state.last_notified_qq_sid.as_deref() != Some(trimmed)
            {
                state.last_notified_qq_sid = Some(trimmed.to_owned());
                state.actions.push_back(HostAction::InvokeAsCallback {
                    name: "callASFromJS".to_owned(),
                    args: vec![HostValue::String(format!("QQLogin#{trimmed}"))],
                });
            }
        }
    }

    fn handle_indexeddb_init(&self, args: &[HostValue]) {
        let parsed: Result<serde_json::Value, String> = match args.first() {
            Some(HostValue::String(raw)) => {
                serde_json::from_str::<serde_json::Value>(raw).map_err(|e| e.to_string())
            }
            Some(HostValue::Object(_)) => Ok(args[0].to_json()),
            _ => Err("missing indexedDBInit params".to_owned()),
        };

        let base_url = self.base_url();
        match parsed {
            Ok(val) => {
                let mut hot_map: HashMap<String, serde_json::Value> = HashMap::new();
                if let Some(map) = val.get("hotMap").and_then(|v| v.as_object()) {
                    for (k, v) in map {
                        hot_map.insert(k.clone(), v.clone());
                    }
                }
                let db_name = val
                    .get("dbName")
                    .and_then(|v| v.as_str())
                    .unwrap_or("aoqi");
                let db_ver = val.get("dbVer").and_then(|v| v.as_i64()).unwrap_or(1);
                let count = hot_map.len();

                self.inner.cache.configure_indexeddb(&base_url, hot_map);
                self.inner.logger.log_src(
                    aoqi_telemetry::LogLevel::Info,
                    "host_bridge",
                    format!("indexedDBInit configured db={db_name} v{db_ver} ({count} hotMap assets)"),
                );
                self.push_action(HostAction::InvokeAsCallback {
                    name: "indexedDBInitFinallyCallback".to_owned(),
                    args: Vec::new(),
                });
            }
            Err(err) => {
                self.inner.logger.log_src(
                    aoqi_telemetry::LogLevel::Warn,
                    "host_bridge",
                    format!("indexedDBInit parse error: {err}"),
                );
                let mut state = self.lock_state();
                state.actions.push_back(HostAction::InvokeAsCallback {
                    name: "indexedDBInitErrorCallback".to_owned(),
                    args: vec![HostValue::String(err)],
                });
                state.actions.push_back(HostAction::InvokeAsCallback {
                    name: "indexedDBInitFinallyCallback".to_owned(),
                    args: Vec::new(),
                });
            }
        }
    }

    fn handle_indexeddb_load(&self, args: &[HostValue]) {
        let url_wv = args
            .first()
            .map(HostValue::to_string_lossy)
            .unwrap_or_default();
        let data_val = match self.inner.cache.indexeddb_load_base64(&url_wv) {
            Some(b64) => HostValue::String(b64),
            None => HostValue::Null,
        };
        self.push_action(HostAction::InvokeAsCallback {
            name: "indexedDBLoadCallback".to_owned(),
            args: vec![HostValue::String(url_wv), data_val],
        });
    }

    fn handle_indexeddb_store(&self, args: &[HostValue]) {
        let url_wv = args
            .first()
            .map(HostValue::to_string_lossy)
            .unwrap_or_default();
        let base64_str = args
            .get(1)
            .map(HostValue::to_string_lossy)
            .unwrap_or_default();
        if url_wv.is_empty() {
            return;
        }
        if let Err(err) = self.inner.cache.indexeddb_store_base64(&url_wv, &base64_str) {
            self.inner.logger.log_src(
                aoqi_telemetry::LogLevel::Warn,
                "host_bridge",
                format!("indexedDBStore failed for {url_wv}: {err}"),
            );
        }
    }

    fn parsed_page_url(&self) -> Option<Url> {
        let raw = self.page_url();
        Url::parse(&raw).ok()
    }

    fn host_from_page_url(&self) -> String {
        let Some(url) = self.parsed_page_url() else {
            return String::new();
        };
        match (url.host_str(), url.port()) {
            (Some(host), Some(port)) => format!("{host}:{port}"),
            (Some(host), None) => host.to_owned(),
            _ => String::new(),
        }
    }

    fn hostname_from_page_url(&self) -> String {
        self.parsed_page_url()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_default()
    }

    fn protocol_from_page_url(&self) -> String {
        self.parsed_page_url()
            .map(|u| format!("{}:", u.scheme()))
            .unwrap_or_else(|| "http:".to_owned())
    }

    fn search_from_page_url(&self) -> String {
        self.parsed_page_url()
            .and_then(|u| u.query().map(|q| format!("?{q}")))
            .unwrap_or_default()
    }

    fn hash_from_page_url(&self) -> String {
        self.parsed_page_url()
            .and_then(|u| {
                u.fragment()
                    .filter(|f| !f.is_empty())
                    .map(|f| format!("#{f}"))
            })
            .unwrap_or_default()
    }

    fn pathname_from_page_url(&self) -> String {
        self.parsed_page_url()
            .map(|u| u.path().to_owned())
            .unwrap_or_default()
    }

    fn query_param(&self, key: &str) -> Option<String> {
        let url = self.parsed_page_url()?;
        for (k, v) in url.query_pairs() {
            if k == key {
                return Some(v.into_owned());
            }
        }
        None
    }

    fn get_from_string(&self) -> String {
        self.query_param("site").unwrap_or_default()
    }

    fn get_ref_string(&self) -> String {
        let referrer = self.lock_state().referrer.clone();
        if !referrer.is_empty() {
            referrer
        } else {
            self.get_from_string()
        }
    }

    fn push_action(&self, action: HostAction) {
        self.lock_state().actions.push_back(action);
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, HostBridgeState> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn format_number(n: f64) -> String {
    if !n.is_finite() {
        return n.to_string();
    }
    if n.fract() == 0.0 && n.abs() < (1i64 << 53) as f64 {
        format!("{}", n as i64)
    } else {
        n.to_string()
    }
}

/// Mirrors `getDomain(url)` in `aoqi.js`:
/// `var urlItems = url.split('/'); if (urlItems.length == 1) return url; return urlItems[2];`
fn extract_js_domain(url: &str) -> String {
    let parts: Vec<&str> = url.split('/').collect();
    if parts.len() == 1 {
        url.to_owned()
    } else {
        parts.get(2).copied().unwrap_or("").to_owned()
    }
}

/// Mirrors JavaScript `decodeURIComponent(val)` used by `aoqi.js::getCookie` and `play.html::jsCookie`.
fn decode_cookie_component(raw: &str) -> String {
    urlencoding::decode(raw)
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_else(|_| raw.to_owned())
}

/// Normalizes official Baitian web-login URLs emitted by Flash `showWebLogin`.
///
/// The Flash SWF passes `http://account.100bt.com/game/auth/login.html?...&action=startgame`,
/// which renders an obsolete Flash `<object>` placeholder in modern browsers. Rewriting
/// `action=startgame` to `action=login` and upgrading to HTTPS opens the working HTML5 login form.
fn normalize_web_login_url(raw: &str) -> String {
    let trimmed = raw.trim();
    let Ok(mut parsed) = Url::parse(trimmed) else {
        return trimmed.to_owned();
    };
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
        return parsed.to_string();
    }
    trimmed.to_owned()
}

fn extract_pay_url(args: &[HostValue]) -> String {
    match args.first() {
        Some(HostValue::String(s)) if !s.trim().is_empty() => s.clone(),
        Some(HostValue::Object(map)) => map
            .get("url")
            .and_then(HostValue::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| DEFAULT_PAY_URL.to_owned()),
        _ => DEFAULT_PAY_URL.to_owned(),
    }
}

fn is_sensitive_cookie_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "btst_uuid" | "btst_f_sessionstr" | "aq_qq_login_sid"
    ) || lower.contains("token")
        || lower.contains("session")
        || lower.contains("secret")
        || lower.contains("pass")
        || lower.contains("sid")
}

fn summarize_call_args(method: &str, args: &[HostValue]) -> String {
    if args.is_empty() {
        return String::new();
    }
    let normalized = method.strip_prefix("window.").unwrap_or(method);

    // Avoid storing sensitive cookie values or large base64 payloads verbatim in diagnostics.
    let raw = match normalized {
        "addCookie" => {
            let key = args
                .first()
                .map(HostValue::to_string_lossy)
                .unwrap_or_default();
            if is_sensitive_cookie_name(&key) {
                format!("\"{key}\", <redacted>")
            } else {
                args.iter().map(HostValue::summary).collect::<Vec<_>>().join(", ")
            }
        }
        "addCookieFromAs" => {
            let slice = match args.first() {
                Some(HostValue::List(list)) => list.as_slice(),
                _ => args,
            };
            let key = slice
                .first()
                .map(HostValue::to_string_lossy)
                .unwrap_or_default();
            if is_sensitive_cookie_name(&key) {
                format!("[\"{key}\", <redacted>]")
            } else {
                args.iter().map(HostValue::summary).collect::<Vec<_>>().join(", ")
            }
        }
        "indexedDBStore" => {
            let url_wv = args
                .first()
                .map(HostValue::to_string_lossy)
                .unwrap_or_default();
            let payload_len = args.get(1).and_then(HostValue::as_str).map_or(0, str::len);
            format!("\"{url_wv}\", <base64 {payload_len} bytes>")
        }
        _ => args.iter().map(HostValue::summary).collect::<Vec<_>>().join(", "),
    };

    truncate_summary(&redact_sensitive(&raw))
}

fn summarize_call_result(method: &str, args: &[HostValue], result: &HostValue) -> String {
    let normalized = method.strip_prefix("window.").unwrap_or(method);
    let should_redact = match normalized {
        "getCookieId" | "getSessionId" | "document.cookie" => !result.to_string_lossy().is_empty(),
        "getCookie" | "jsCookie" => args
            .first()
            .map(HostValue::to_string_lossy)
            .is_some_and(|k| is_sensitive_cookie_name(&k) && !result.is_nullish()),
        _ => false,
    };
    if should_redact {
        return "<redacted>".to_owned();
    }
    truncate_summary(&redact_sensitive(&result.summary()))
}

fn truncate_summary(text: &str) -> String {
    if text.chars().count() <= MAX_LOG_SUMMARY_CHARS {
        text.to_owned()
    } else {
        let mut out = truncate_chars(text, MAX_LOG_SUMMARY_CHARS.saturating_sub(1));
        out.push('…');
        out
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
    use base64::Engine as _;

    use super::*;

    struct TempCacheDir(PathBuf);

    impl TempCacheDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(1);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "aoqi_compat_bridge_{label}_{}_{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp cache dir");
            Self(path)
        }

        fn cache(&self) -> AssetCache {
            AssetCache::open(self.0.clone(), 1024 * 1024).expect("open cache")
        }
    }

    impl Drop for TempCacheDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn host_value_helpers_and_json_roundtrip() {
        let mut map = BTreeMap::new();
        map.insert("flag".to_owned(), HostValue::Bool(true));
        map.insert("count".to_owned(), HostValue::Number(42.0));
        map.insert(
            "items".to_owned(),
            HostValue::List(vec![HostValue::from("a"), HostValue::Null]),
        );
        let obj = HostValue::Object(map);

        assert!(obj.to_bool());
        assert!(!HostValue::Undefined.to_bool());
        assert!(!HostValue::Null.to_bool());
        assert!(!HostValue::Number(0.0).to_bool());
        assert!(HostValue::Number(3.5).to_bool());
        assert!(!HostValue::from("").to_bool());
        assert!(HostValue::from("ok").to_bool());
        assert_eq!(HostValue::Number(42.0).to_string_lossy(), "42");
        assert_eq!(HostValue::Number(3.25).to_string_lossy(), "3.25");

        let json = obj.to_json();
        assert_eq!(json["flag"], true);
        assert_eq!(json["count"], 42.0);
        assert_eq!(json["items"][0], "a");
        assert_eq!(HostValue::from_json(&json), obj);
    }

    #[test]
    fn url_page_info_and_eval_methods_match_play_html_and_aoqi_js() {
        let tmp = TempCacheDir::new("url_info");
        let bridge = AoqiHostBridge::with_urls(
            "http://aoqi.100bt.com/play/play.html?site=official&loginSrc=qq_web#zone2",
            DEFAULT_BASE_URL,
            tmp.cache(),
            Logger::in_memory(),
        );

        assert_eq!(
            bridge.call("getHref", &[]),
            HostValue::from(
                "http://aoqi.100bt.com/play/play.html?site=official&loginSrc=qq_web#zone2"
            )
        );
        assert_eq!(
            bridge.call("getHost", &[]),
            HostValue::from("aoqi.100bt.com")
        );
        assert_eq!(bridge.call("getProtocol", &[]), HostValue::from("http:"));
        assert_eq!(bridge.call("getFrom", &[]), HostValue::from("official"));
        assert_eq!(bridge.call("getRef", &[]), HostValue::from("official"));
        assert_eq!(bridge.call("getSN", &[]), HostValue::from("official"));
        assert_eq!(bridge.call("getUrlHash", &[]), HostValue::from("#zone2"));
        assert_eq!(
            bridge.call("getQS", &[HostValue::from("site")]),
            HostValue::from("official")
        );
        assert_eq!(
            bridge.call("getQS", &[HostValue::from("missing")]),
            HostValue::Null
        );
        assert_eq!(bridge.call("getLoginSrc", &[]), HostValue::from("qq_web"));
        assert_eq!(bridge.call("getDomainPrefix", &[]), HostValue::Null);
        assert_eq!(bridge.call("getOS", &[]), HostValue::from("Win10"));
        assert_eq!(
            bridge.call("_encodeURI", &[HostValue::from("a b/c?d=1")]),
            HostValue::from("a%20b%2Fc%3Fd%3D1")
        );

        // Referrer overrides getFrom for getRef / getSN.
        bridge.set_referrer("https://www.100bt.com/aoqi/index.html");
        assert_eq!(
            bridge.call("getRef", &[]),
            HostValue::from("https://www.100bt.com/aoqi/index.html")
        );
        assert_eq!(bridge.call("getSN", &[]), HostValue::from("www.100bt.com"));

        // Direct property lookups, eval(), and inline JS wrapper functions.
        assert_eq!(
            bridge.call("window.location.href", &[]),
            HostValue::from(bridge.page_url())
        );
        assert_eq!(
            bridge.call("document.location.href", &[]),
            HostValue::from(bridge.page_url())
        );
        assert_eq!(
            bridge.call("eval", &[HostValue::from("window.location.href")]),
            HostValue::from(bridge.page_url())
        );
        assert_eq!(
            bridge.call("function(){ return document.location.href; }", &[]),
            HostValue::from(bridge.page_url())
        );
    }

    #[test]
    fn cookie_operations_and_sync_cookies_trigger_qq_login_callback() {
        let tmp = TempCacheDir::new("cookies");
        let bridge = AoqiHostBridge::new(tmp.cache(), Logger::in_memory());

        assert_eq!(
            bridge.call("getCookie", &[HostValue::from("missing")]),
            HostValue::Null
        );
        assert_eq!(bridge.call("getCookieId", &[]), HostValue::from(""));
        assert_eq!(bridge.call("getSessionId", &[]), HostValue::from(""));
        assert_eq!(
            bridge.call("isChrome80CookieIssueUser", &[]),
            HostValue::Bool(false)
        );
        assert_eq!(bridge.cookie_header(), None);

        // addCookie + addCookieFromAs + delCookie
        bridge.call(
            "addCookie",
            &[
                HostValue::from("btst_uuid"),
                HostValue::from("uuid-secret-1"),
                HostValue::from(3600_000),
                HostValue::from(".100bt.com"),
            ],
        );
        bridge.call(
            "addCookieFromAs",
            &[HostValue::List(vec![
                HostValue::from("btst_f_sessionstr"),
                HostValue::from("sess-secret-2"),
                HostValue::from(3600_000),
            ])],
        );

        assert_eq!(
            bridge.call("getCookieId", &[]),
            HostValue::from("uuid-secret-1")
        );
        assert_eq!(
            bridge.call("getSessionId", &[]),
            HostValue::from("sess-secret-2")
        );
        assert_eq!(
            bridge.cookie_header().as_deref(),
            Some("btst_f_sessionstr=sess-secret-2; btst_uuid=uuid-secret-1")
        );

        // Diagnostics log must redact sensitive session cookies.
        let calls = bridge.recent_calls();
        for entry in &calls {
            assert!(!entry.args_summary.contains("uuid-secret-1"));
            assert!(!entry.args_summary.contains("sess-secret-2"));
            assert!(!entry.result_summary.contains("uuid-secret-1"));
            assert!(!entry.result_summary.contains("sess-secret-2"));
        }

        // delCookie removes the cookie.
        bridge.call("delCookie", &[HostValue::from("btst_uuid")]);
        assert_eq!(
            bridge.call("getCookie", &[HostValue::from("btst_uuid")]),
            HostValue::Null
        );

        // sync_cookies with aq_qq_login_sid queues callASFromJS("QQLogin#<sid>") once.
        let cookies = vec![
            LoginSessionCookie {
                name: "btst_uuid".to_owned(),
                value: "u-99".to_owned(),
                domain: ".100bt.com".to_owned(),
                path: "/".to_owned(),
            },
            LoginSessionCookie {
                name: "aq_qq_login_sid".to_owned(),
                value: "QQSID_888".to_owned(),
                domain: ".100bt.com".to_owned(),
                path: "/".to_owned(),
            },
        ];
        bridge.sync_cookies(&cookies);
        let actions = bridge.drain_actions();
        assert_eq!(
            actions,
            vec![HostAction::InvokeAsCallback {
                name: "callASFromJS".to_owned(),
                args: vec![HostValue::from("QQLogin#QQSID_888")],
            }]
        );

        // Re-syncing identical aq_qq_login_sid does not emit duplicate callbacks.
        bridge.sync_cookies(&cookies);
        assert!(bridge.drain_actions().is_empty());
    }

    #[test]
    fn indexeddb_init_store_load_callback_lifecycle() {
        let tmp = TempCacheDir::new("idb_flow");
        let bridge = AoqiHostBridge::new(tmp.cache(), Logger::in_memory());

        let init_json = r#"{"dbName":"aoqi_cache","dbVer":2,"hotMap":{"common.swf":5,"ui/login.swf":"v1"}}"#;
        bridge.call("indexedDBInit", &[HostValue::from(init_json)]);
        assert_eq!(
            bridge.drain_actions(),
            vec![HostAction::InvokeAsCallback {
                name: "indexedDBInitFinallyCallback".to_owned(),
                args: vec![],
            }]
        );

        let asset_url = "http://aoqi.100bt.com/play/common~20260618.swf";

        // Load before store -> invokes indexedDBLoadCallback(urlWV, null).
        bridge.call("indexedDBLoad", &[HostValue::from(asset_url)]);
        assert_eq!(
            bridge.drain_actions(),
            vec![HostAction::InvokeAsCallback {
                name: "indexedDBLoadCallback".to_owned(),
                args: vec![HostValue::from(asset_url), HostValue::Null],
            }]
        );

        // Store base64 payload, then load -> invokes indexedDBLoadCallback(urlWV, b64).
        let b64 = BASE64_STANDARD.encode(b"CWS\x0aaoqi-common-swf-payload");
        bridge.call(
            "indexedDBStore",
            &[HostValue::from(asset_url), HostValue::from(b64.as_str())],
        );
        assert!(bridge.drain_actions().is_empty());

        bridge.call("indexedDBLoad", &[HostValue::from(asset_url)]);
        assert_eq!(
            bridge.drain_actions(),
            vec![HostAction::InvokeAsCallback {
                name: "indexedDBLoadCallback".to_owned(),
                args: vec![HostValue::from(asset_url), HostValue::from(b64)],
            }]
        );

        // Malformed indexedDBInit still emits error + finally callbacks so SWF never hangs.
        bridge.call("indexedDBInit", &[HostValue::from("{not-json")]);
        let err_actions = bridge.drain_actions();
        assert_eq!(err_actions.len(), 2);
        assert!(matches!(
            &err_actions[0],
            HostAction::InvokeAsCallback { name, .. } if name == "indexedDBInitErrorCallback"
        ));
        assert_eq!(
            err_actions[1],
            HostAction::InvokeAsCallback {
                name: "indexedDBInitFinallyCallback".to_owned(),
                args: vec![],
            }
        );
    }

    #[test]
    fn auth_overlay_and_capability_methods_emit_expected_actions_and_values() {
        let tmp = TempCacheDir::new("auth_overlays");
        let bridge = AoqiHostBridge::new(tmp.cache(), Logger::in_memory());

        bridge.call(
            "showWebLogin",
            &[HostValue::from("https://service.100bt.com/login?game=aoqi")],
        );
        bridge.call(
            "navToQQLogin",
            &[HostValue::from("https://graph.qq.com/oauth2.0/authorize?client_id=1")],
        );
        bridge.call(
            "window.showAccountSupport",
            &[HostValue::from("https://service.100bt.com/support")],
        );
        bridge.call("window.closeAccountSupport", &[]);
        bridge.call(
            "showUrlInGame",
            &[HostValue::from("http://aoqi.100bt.com/act/1")],
        );
        bridge.call("closeUrlInGame", &[]);
        bridge.call("showVBox", &[]);
        bridge.call("closeVBox", &[]);
        bridge.call(
            "showPayDialog",
            &[HostValue::from("https://pay.100bt.com/order?id=7")],
        );
        bridge.call(
            "showBattleByInnerHtml",
            &[
                HostValue::from("http://aoqi.100bt.com/h5/battle.html"),
                HostValue::from(r#"{"bi":1}"#),
            ],
        );

        let actions = bridge.drain_actions();
        assert_eq!(
            actions,
            vec![
                HostAction::OpenWebLogin {
                    url: "https://service.100bt.com/login?game=aoqi".to_owned(),
                    kind: "web".to_owned(),
                },
                HostAction::OpenWebLogin {
                    url: "https://graph.qq.com/oauth2.0/authorize?client_id=1".to_owned(),
                    kind: "qq".to_owned(),
                },
                HostAction::OpenExternalOverlay {
                    url: "https://service.100bt.com/support".to_owned(),
                    kind: "account_support".to_owned(),
                },
                HostAction::CloseOverlay,
                HostAction::InvokeAsCallback {
                    name: "onAccountSupportClosed".to_owned(),
                    args: vec![],
                },
                HostAction::OpenExternalOverlay {
                    url: "http://aoqi.100bt.com/act/1".to_owned(),
                    kind: "in_game_url".to_owned(),
                },
                HostAction::CloseOverlay,
                HostAction::OpenExternalOverlay {
                    url: DEFAULT_VBOX_URL.to_owned(),
                    kind: "vbox".to_owned(),
                },
                HostAction::CloseOverlay,
                HostAction::InvokeAsCallback {
                    name: "callASFromJS".to_owned(),
                    args: vec![HostValue::from("closeVBox")],
                },
                HostAction::OpenExternalOverlay {
                    url: "https://pay.100bt.com/order?id=7".to_owned(),
                    kind: "pay".to_owned(),
                },
                HostAction::OpenExternalOverlay {
                    url: "http://aoqi.100bt.com/h5/battle.html".to_owned(),
                    kind: "h5_battle".to_owned(),
                },
            ]
        );

        // Capability & telemetry stubs
        assert_eq!(bridge.call("canSupportH5Canvas", &[]), HostValue::Bool(true));
        assert_eq!(
            bridge.call("canSupportH5WebAssembly", &[]),
            HostValue::Bool(true)
        );
        assert_eq!(
            bridge.call("addFav", &[HostValue::from("top")]),
            HostValue::from("callsuccess")
        );
        assert_eq!(
            bridge.call("getYidunLoginToken", &[]),
            HostValue::from("")
        );
        bridge.call("requestYidunLoginToken", &[]);
        assert_eq!(
            bridge.call("getYidunLoginToken", &[]),
            HostValue::from("-1")
        );
        bridge.call("clearYidunLoginToken", &[]);
        assert_eq!(
            bridge.call("getYidunLoginToken", &[]),
            HostValue::from("")
        );
        bridge.call("requestYidunRegisterToken", &[]);
        assert_eq!(
            bridge.call("getYidunResiterToken", &[]),
            HostValue::from("-1")
        );
        bridge.call("clearYidunRegisterToken", &[]);
        assert_eq!(
            bridge.call("getYidunResiterToken", &[]),
            HostValue::from("")
        );

        for stub in [
            "sendUserEvent",
            "sendEventStatistics",
            "sendResourceData",
            "addIOErrorLog",
            "addHttpReqFailLog",
            "addSocketConnectFailLog",
            "setNeedAddFav",
            "hideLoadLayer",
            "setHomePage",
            "logout",
        ] {
            assert_eq!(bridge.call(stub, &[]), HostValue::Undefined);
        }
    }

    #[test]
    fn recent_calls_ring_buffer_is_capped_and_marks_unhandled() {
        let tmp = TempCacheDir::new("ring_cap");
        let bridge = AoqiHostBridge::new(tmp.cache(), Logger::in_memory());

        for i in 0..150 {
            if i == 149 {
                let res = bridge.call("totallyUnknownHostFn", &[HostValue::from(i)]);
                assert_eq!(res, HostValue::Undefined);
            } else {
                bridge.call("getOS", &[]);
            }
        }

        let recent = bridge.recent_calls();
        assert_eq!(recent.len(), EXTERNAL_INTERFACE_LOG_CAP);
        assert!(recent[0].handled);
        assert_eq!(recent[0].method, "getOS");
        let last = recent.last().unwrap();
        assert_eq!(last.method, "totallyUnknownHostFn");
        assert!(!last.handled);
    }

    #[test]
    fn nav_to_qq_login_clears_stale_sid_and_allows_relogin_on_sync() {
        let tmp = TempCacheDir::new("qq_relogin");
        let bridge = AoqiHostBridge::new(tmp.cache(), Logger::in_memory());

        let qq_cookie = vec![LoginSessionCookie {
            name: "aq_qq_login_sid".to_owned(),
            value: "SID_RELOGIN_1".to_owned(),
            domain: ".100bt.com".to_owned(),
            path: "/".to_owned(),
        }];
        bridge.sync_cookies(&qq_cookie);
        assert_eq!(bridge.drain_actions().len(), 1);

        // Triggering navToQQLogin clears aq_qq_login_sid and resets dedupe tracker.
        bridge.call(
            "navToQQLogin",
            &[HostValue::from("https://graph.qq.com/oauth2.0/authorize")],
        );
        assert_eq!(
            bridge.call("getCookie", &[HostValue::from("aq_qq_login_sid")]),
            HostValue::Null
        );
        assert_eq!(
            bridge.drain_actions(),
            vec![HostAction::OpenWebLogin {
                url: "https://graph.qq.com/oauth2.0/authorize".to_owned(),
                kind: "qq".to_owned(),
            }]
        );

        // Syncing again after a fresh QQ login fires callASFromJS again.
        bridge.sync_cookies(&qq_cookie);
        assert_eq!(
            bridge.drain_actions(),
            vec![HostAction::InvokeAsCallback {
                name: "callASFromJS".to_owned(),
                args: vec![HostValue::from("QQLogin#SID_RELOGIN_1")],
            }]
        );
    }

    #[test]
    fn add_cookie_negative_expiry_js_cookie_and_logout_behavior() {
        let tmp = TempCacheDir::new("cookie_edge");
        let bridge = AoqiHostBridge::new(tmp.cache(), Logger::in_memory());

        // jsCookie returns empty string on miss (matching play.html), sets on 2+ args.
        assert_eq!(
            bridge.call("jsCookie", &[HostValue::from("pref_lang")]),
            HostValue::from("")
        );
        bridge.call(
            "jsCookie",
            &[HostValue::from("pref_lang"), HostValue::from("zh_CN")],
        );
        assert_eq!(
            bridge.call("jsCookie", &[HostValue::from("pref_lang")]),
            HostValue::from("zh_CN")
        );

        // Negative expiresMs in addCookie deletes the cookie.
        bridge.call(
            "addCookie",
            &[
                HostValue::from("temp_flag"),
                HostValue::from("1"),
                HostValue::from(5000),
            ],
        );
        assert_eq!(
            bridge.call("getCookie", &[HostValue::from("temp_flag")]),
            HostValue::from("1")
        );
        bridge.call(
            "addCookie",
            &[
                HostValue::from("temp_flag"),
                HostValue::from(""),
                HostValue::from(-1000),
            ],
        );
        assert_eq!(
            bridge.call("getCookie", &[HostValue::from("temp_flag")]),
            HostValue::Null
        );

        // logout clears session cookies but keeps unrelated preference cookies.
        bridge.set_cookie("btst_uuid", "u1");
        bridge.set_cookie("btst_f_sessionstr", "s1");
        bridge.set_cookie("aq_qq_login_sid", "q1");
        bridge.call("logout", &[]);
        assert_eq!(bridge.get_cookie("btst_uuid"), None);
        assert_eq!(bridge.get_cookie("btst_f_sessionstr"), None);
        assert_eq!(bridge.get_cookie("aq_qq_login_sid"), None);
        assert_eq!(bridge.get_cookie("pref_lang").as_deref(), Some("zh_CN"));
    }

    #[test]
    fn show_pay_dialog_object_wenjuan_and_call_as_actions() {
        let tmp = TempCacheDir::new("pay_wenjuan");
        let bridge = AoqiHostBridge::new(tmp.cache(), Logger::in_memory());

        let mut pay_obj = BTreeMap::new();
        pay_obj.insert("goodsName".to_owned(), HostValue::from("VIP"));
        bridge.call("showPayDialog", &[HostValue::Object(pay_obj)]);

        let mut pay_obj_with_url = BTreeMap::new();
        pay_obj_with_url.insert(
            "url".to_owned(),
            HostValue::from("https://pay.100bt.com/custom"),
        );
        bridge.call("showPayDialog", &[HostValue::Object(pay_obj_with_url)]);

        bridge.call("wenjuan", &[HostValue::from(42)]);
        bridge.call("callAS", &[HostValue::from("closeSocket")]);
        bridge.call("navToHelp", &[]);
        bridge.call("loadIFrame", &[HostValue::from("http://aoqi.100bt.com/share")]);

        assert_eq!(
            bridge.drain_actions(),
            vec![
                HostAction::OpenExternalOverlay {
                    url: DEFAULT_PAY_URL.to_owned(),
                    kind: "pay".to_owned(),
                },
                HostAction::OpenExternalOverlay {
                    url: "https://pay.100bt.com/custom".to_owned(),
                    kind: "pay".to_owned(),
                },
                HostAction::CloseOverlay,
                HostAction::InvokeAsCallback {
                    name: "afterCloseWenJuan".to_owned(),
                    args: vec![HostValue::from(42)],
                },
                HostAction::InvokeAsCallback {
                    name: "callASFromJS".to_owned(),
                    args: vec![HostValue::from("closeSocket")],
                },
                HostAction::OpenExternalOverlay {
                    url: DEFAULT_HELP_URL.to_owned(),
                    kind: "help".to_owned(),
                },
                HostAction::OpenExternalOverlay {
                    url: "http://aoqi.100bt.com/share".to_owned(),
                    kind: "iframe".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn indexeddb_unlisted_asset_and_version_mismatch_return_null_callback() {
        let tmp = TempCacheDir::new("idb_miss");
        let bridge = AoqiHostBridge::new(tmp.cache(), Logger::in_memory());

        let init_json = r#"{"dbName":"aoqi","dbVer":1,"hotMap":{"common.swf":1}}"#;
        bridge.call("indexedDBInit", &[HostValue::from(init_json)]);
        let _ = bridge.drain_actions();

        let b64 = BASE64_STANDARD.encode(b"payload-v1");
        let v1_url = "http://aoqi.100bt.com/play/common~100.swf";
        let v2_url = "http://aoqi.100bt.com/play/common~101.swf";
        let unlisted_url = "http://aoqi.100bt.com/play/other~100.swf";

        bridge.call("indexedDBStore", &[HostValue::from(v1_url), HostValue::from(b64.as_str())]);
        bridge.call(
            "indexedDBStore",
            &[HostValue::from(unlisted_url), HostValue::from(b64.as_str())],
        );

        bridge.call("indexedDBLoad", &[HostValue::from(v2_url)]);
        bridge.call("indexedDBLoad", &[HostValue::from(unlisted_url)]);

        assert_eq!(
            bridge.drain_actions(),
            vec![
                HostAction::InvokeAsCallback {
                    name: "indexedDBLoadCallback".to_owned(),
                    args: vec![HostValue::from(v2_url), HostValue::Null],
                },
                HostAction::InvokeAsCallback {
                    name: "indexedDBLoadCallback".to_owned(),
                    args: vec![HostValue::from(unlisted_url), HostValue::Null],
                },
            ]
        );
    }

    #[test]
    fn eval_location_properties_and_cloned_bridge_share_state() {
        let tmp = TempCacheDir::new("eval_clone");
        let bridge = AoqiHostBridge::with_urls(
            "https://aoqi.100bt.com:8443/play/play.html?site=4399#lobby",
            DEFAULT_BASE_URL,
            tmp.cache(),
            Logger::in_memory(),
        );
        let cloned = bridge.clone();
        cloned.set_cookie("k", "v");
        cloned.set_referrer("https://www.4399.com/");

        assert_eq!(
            bridge.call("window.location.host", &[]),
            HostValue::from("aoqi.100bt.com:8443")
        );
        assert_eq!(
            bridge.call("window.location.hostname", &[]),
            HostValue::from("aoqi.100bt.com")
        );
        assert_eq!(
            bridge.call("window.location.protocol", &[]),
            HostValue::from("https:")
        );
        assert_eq!(
            bridge.call("window.location.search", &[]),
            HostValue::from("?site=4399")
        );
        assert_eq!(
            bridge.call("window.location.hash", &[]),
            HostValue::from("#lobby")
        );
        assert_eq!(
            bridge.call("window.location.pathname", &[]),
            HostValue::from("/play/play.html")
        );
        assert_eq!(
            bridge.call("document.cookie", &[]),
            HostValue::from("k=v")
        );
        assert_eq!(
            bridge.call("document.referrer", &[]),
            HostValue::from("https://www.4399.com/")
        );
        assert_eq!(
            bridge.call("eval", &[HostValue::from("document.location.host")]),
            HostValue::from("aoqi.100bt.com:8443")
        );
        assert_eq!(
            bridge.call("eval", &[HostValue::from("unrecognizedExpression()")]),
            HostValue::Null
        );
        assert!(bridge
            .call("window.navigator.userAgent", &[])
            .as_str()
            .unwrap()
            .contains("Chrome"));
    }

    #[test]
    fn show_web_login_rewrites_baitian_startgame_to_https_html5_login() {
        let tmp = TempCacheDir::new("login_url_rewrite");
        let bridge = AoqiHostBridge::new(tmp.cache(), Logger::in_memory());

        bridge.call(
            "showWebLogin",
            &[HostValue::from(
                "http://account.100bt.com/game/auth/login.html?gameName=aoqi&action=startgame&redirect=http%3A%2F%2Faoqi.100bt.com%2Fplay%2Fplay.html",
            )],
        );

        let actions = bridge.drain_actions();
        assert_eq!(actions.len(), 1);
        match &actions[0] {
            HostAction::OpenWebLogin { url, kind } => {
                assert_eq!(kind, "web");
                assert!(url.starts_with("https://account.100bt.com/game/auth/login.html?"));
                assert!(url.contains("action=login"));
                assert!(!url.contains("action=startgame"));
                assert!(url.contains("gameName=aoqi"));
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn get_cookie_and_js_cookie_url_decode_percent_encoded_baitian_cookies() {
        let tmp = TempCacheDir::new("cookie_decode");
        let bridge = AoqiHostBridge::new(tmp.cache(), Logger::in_memory());

        bridge.sync_cookies(&[LoginSessionCookie {
            name: "game_auth_sid".to_owned(),
            value: "gameId%3D7%2CduoduoId%3D12345".to_owned(),
            domain: ".100bt.com".to_owned(),
            path: "/".to_owned(),
        }]);

        // HTTP Cookie header preserves raw percent-encoded representation.
        assert_eq!(
            bridge.cookie_header().as_deref(),
            Some("game_auth_sid=gameId%3D7%2CduoduoId%3D12345")
        );
        // JS getCookie() & jsCookie() run decodeURIComponent matching aoqi.js / play.html.
        assert_eq!(
            bridge.call("getCookie", &[HostValue::from("game_auth_sid")]),
            HostValue::from("gameId=7,duoduoId=12345")
        );
        assert_eq!(
            bridge.call("jsCookie", &[HostValue::from("game_auth_sid")]),
            HostValue::from("gameId=7,duoduoId=12345")
        );
        // addCookie percent-encodes on write and decodes back cleanly on read.
        bridge.call(
            "addCookie",
            &[
                HostValue::from("custom_kv"),
                HostValue::from("a=1,b=2"),
                HostValue::from(3600_000),
            ],
        );
        assert_eq!(
            bridge.call("getCookie", &[HostValue::from("custom_kv")]),
            HostValue::from("a=1,b=2")
        );
    }
}
