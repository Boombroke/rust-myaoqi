//! Async HTTP/HTTPS, disk-cached asset, SHA-256 patch-verified, and packet-tapped
//! TCP socket navigator backend for the pure-Rust Aoqi Legend Flash engine.

use std::borrow::Cow;
use std::collections::HashSet;
use std::future::Future;
use std::io::ErrorKind;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::{anyhow, Context};
use aoqi_cache::AssetCache;
use aoqi_compat::{AoqiHostBridge, HostValue, PacketTap, PatchManifest, PatchVerifyStatus};
use aoqi_protocol::encode_xt_json;
use aoqi_telemetry::{LogLevel, Logger};
use async_channel::{Receiver, Sender, TryRecvError};
use futures::task::LocalSpawnExt;
use reqwest::cookie::CookieStore;
use reqwest::header::{HeaderName, HeaderValue, COOKIE, REFERER};
use ruffle_common::url_ext::UrlExt;
use ruffle_core::backend::navigator::{
    async_return, create_fetch_error, create_specific_fetch_error, get_encoding, ErrorResponse,
    NavigationMethod, NavigatorBackend, OwnedFuture, Request, SocketMode, SuccessResponse,
};
use ruffle_core::indexmap::IndexMap;
use ruffle_core::loader::Error as LoaderError;
use ruffle_core::socket::{ConnectionState, SocketAction, SocketHandle};
use ruffle_core::swf::Encoding;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use url::{ParseError, Url};

const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

const AOQI_ALLOWED_DOMAINS: &[&str] = &["100bt.com", "9aoqi.com", "a0bi.com", "pjx.com"];

const CACHEABLE_EXTENSIONS: &[&str] = &[
    ".swf", ".fui", ".xml", ".png", ".jpg", ".jpeg", ".gif", ".webp", ".mp3", ".wav", ".json",
    ".txt", ".bin", ".dat", ".cfg", ".ini", ".css", ".js", ".svg", ".fnt", ".ttf", ".otf", ".zip",
];

const DYNAMIC_EXTENSIONS: &[&str] = &[".php", ".jsp", ".aspx", ".asp", ".do", ".action", ".cgi"];

const MEMORY_CHUNK_SIZE: usize = 64 * 1024;

static NEXT_SOCKET_ID: AtomicU64 = AtomicU64::new(1);

/// Configuration parameters for [`AoqiNavigatorBackend`].
#[derive(Debug, Clone)]
pub struct AoqiNavigatorConfig {
    pub base_url: Url,
    pub referer: String,
    pub socket_mode: SocketMode,
    pub extra_allowed_hosts: HashSet<String>,
    pub upgrade_to_https: bool,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
}

impl AoqiNavigatorConfig {
    pub fn new(base_url: Url, referer: impl Into<String>) -> Self {
        Self {
            base_url,
            referer: referer.into(),
            socket_mode: SocketMode::Allow,
            extra_allowed_hosts: HashSet::new(),
            upgrade_to_https: false,
            connect_timeout: Duration::from_secs(15),
            request_timeout: Duration::from_secs(45),
        }
    }
}

#[derive(Debug, Clone)]
struct ActiveSocketEntry {
    id: u64,
    host: String,
    port: u16,
    outbound_tx: Sender<Vec<u8>>,
}

/// Shared registry of active live TCP game sockets opened by Flash, enabling
/// direct host-side raw frame and SmartFox `%xt%`/JSON packet injection.
#[derive(Clone, Default, Debug)]
pub struct SocketRegistry {
    inner: Arc<Mutex<Vec<ActiveSocketEntry>>>,
}

impl SocketRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn register(&self, id: u64, host: String, port: u16, outbound_tx: Sender<Vec<u8>>) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.push(ActiveSocketEntry {
            id,
            host,
            port,
            outbound_tx,
        });
    }

    fn unregister(&self, id: u64) -> usize {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|entry| entry.id != id);
        guard.len()
    }

    /// Returns the number of currently connected sockets.
    pub fn connected_count(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Returns `true` if at least one live TCP socket is connected.
    pub fn has_active_socket(&self) -> bool {
        self.connected_count() > 0
    }

    /// Lists `(host, port)` of all active sockets.
    pub fn active_endpoints(&self) -> Vec<(String, u16)> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|e| (e.host.clone(), e.port))
            .collect()
    }

    /// Sends raw bytes directly over the active game socket (preferring non-843
    /// SmartFox game sockets over Flash crossdomain policy port 843).
    pub fn send_raw_frame(&self, bytes: Vec<u8>) -> anyhow::Result<()> {
        let tx = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .iter()
                .rev()
                .find(|entry| entry.port != 843)
                .or_else(|| guard.last())
                .map(|entry| entry.outbound_tx.clone())
        };

        let tx = tx.ok_or_else(|| anyhow!("no active game TCP socket is connected"))?;
        tx.try_send(bytes)
            .map_err(|e| anyhow!("failed to enqueue outbound socket frame: {e}"))?;
        Ok(())
    }

    /// Encodes a SmartFoxServer JSON Xt packet with trailing NUL (`\0`) terminator
    /// and transmits it over the active game socket.
    pub fn send_xt(
        &self,
        ext: &str,
        cmd: &str,
        room_id: i32,
        params: &serde_json::Value,
    ) -> anyhow::Result<()> {
        let mut wire = encode_xt_json(ext, cmd, room_id, params).into_bytes();
        wire.push(0);
        self.send_raw_frame(wire)
    }
}

/// Live `reqwest::cookie::CookieStore` backed directly by [`AoqiHostBridge`],
/// keeping HTTP requests, redirects, and ActionScript `getCookie`/`addCookie`
/// synchronized through one single cookie jar.
struct BridgeCookieStore {
    bridge: AoqiHostBridge,
}

impl CookieStore for BridgeCookieStore {
    fn set_cookies(&self, cookie_headers: &mut dyn Iterator<Item = &HeaderValue>, _url: &Url) {
        for raw_val in cookie_headers {
            let Ok(text) = raw_val.to_str() else {
                continue;
            };
            let mut parts = text.split(';');
            let Some(first) = parts.next() else {
                continue;
            };
            let Some((raw_name, raw_value)) = first.split_once('=') else {
                continue;
            };
            let name = raw_name.trim();
            if name.is_empty() {
                continue;
            }
            let value = raw_value.trim();

            let mut expired = false;
            for attr in parts {
                let attr = attr.trim();
                if let Some((k, v)) = attr.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("max-age") {
                        if v.trim().parse::<i64>().is_ok_and(|secs| secs <= 0) {
                            expired = true;
                        }
                    } else if k.trim().eq_ignore_ascii_case("expires")
                        && v.contains("1970")
                    {
                        expired = true;
                    }
                }
            }

            if expired {
                self.bridge.remove_cookie(name);
            } else {
                self.bridge.set_cookie(name, value);
            }
        }
    }

    fn cookies(&self, _url: &Url) -> Option<HeaderValue> {
        let header = self.bridge.cookie_header()?;
        HeaderValue::from_str(&header).ok()
    }
}

/// Checks whether a TCP socket connection to `(host, port)` is permitted under
/// `mode`, auto-allowing Aoqi/Baitian domains (`100bt.com`, `9aoqi.com`,
/// `a0bi.com`, `pjx.com`), loopback addresses, and explicit allow-list entries.
pub fn is_allowed_socket_host(
    host: &str,
    port: u16,
    mode: SocketMode,
    extra_allowed: &HashSet<String>,
) -> bool {
    match mode {
        SocketMode::Deny => return false,
        SocketMode::Allow => return true,
        SocketMode::Ask => {}
    }

    let normalized = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }

    if normalized == "localhost"
        || normalized
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    {
        return true;
    }

    if AOQI_ALLOWED_DOMAINS.iter().any(|domain| {
        normalized == *domain
            || normalized
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    }) {
        return true;
    }

    let host_port = format!("{normalized}:{port}");
    extra_allowed
        .iter()
        .any(|entry| entry.eq_ignore_ascii_case(&normalized) || entry.eq_ignore_ascii_case(&host_port))
}

/// Determines whether a successful HTTP GET response should be stored in
/// [`AssetCache`] (static SWF/XML/media/text game assets, excluding dynamic APIs).
pub fn is_cacheable_get_response(url: &Url, content_type: Option<&str>) -> bool {
    let path_lower = url.path().to_ascii_lowercase();

    if DYNAMIC_EXTENSIONS
        .iter()
        .any(|ext| path_lower.ends_with(ext))
    {
        return false;
    }
    if path_lower.contains("/login")
        || path_lower.contains("/logout")
        || path_lower.contains("/oauth")
        || path_lower.contains("/api/")
    {
        return false;
    }

    if CACHEABLE_EXTENSIONS
        .iter()
        .any(|ext| path_lower.ends_with(ext))
    {
        return true;
    }

    if let Some(ct) = content_type {
        let ct_lower = ct.to_ascii_lowercase();
        if ct_lower.contains("shockwave-flash")
            || ct_lower.contains("application/xml")
            || ct_lower.contains("text/xml")
            || ct_lower.starts_with("image/")
            || ct_lower.starts_with("audio/")
            || ct_lower.starts_with("font/")
        {
            return true;
        }
    }

    false
}

/// Custom `NavigatorBackend` with live cookie/Referer injection, local LRU disk
/// cache, SHA-256 verified compatibility patches, and full SmartFox TCP tapping.
pub struct AoqiNavigatorBackend {
    scene_layers: crate::scene_layers::SceneLayers,
    closed_movie: Arc<std::sync::atomic::AtomicBool>,
    spawner: futures::executor::LocalSpawner,
    runtime: tokio::runtime::Handle,
    client: reqwest::Client,
    base_url: Url,
    referer: String,
    upgrade_to_https: bool,
    socket_mode: SocketMode,
    extra_allowed_hosts: HashSet<String>,
    bridge: AoqiHostBridge,
    packet_tap: PacketTap,
    cache: AssetCache,
    patch_manifest: Arc<RwLock<PatchManifest>>,
    sockets: SocketRegistry,
    logger: Logger,
}

impl AoqiNavigatorBackend {
    #[expect(clippy::too_many_arguments)]
    pub fn new(
        config: AoqiNavigatorConfig,
        spawner: futures::executor::LocalSpawner,
        runtime: tokio::runtime::Handle,
        bridge: AoqiHostBridge,
        packet_tap: PacketTap,
        cache: AssetCache,
        patch_manifest: Arc<RwLock<PatchManifest>>,
        sockets: SocketRegistry,
        logger: Logger,
    ) -> anyhow::Result<Self> {
        let cookie_store = Arc::new(BridgeCookieStore {
            bridge: bridge.clone(),
        });

        let client = reqwest::Client::builder()
            .user_agent(DEFAULT_USER_AGENT)
            .cookie_provider(cookie_store)
            .tcp_nodelay(true)
            .pool_max_idle_per_host(32)
            .pool_idle_timeout(Duration::from_secs(90))
            .connect_timeout(config.connect_timeout)
            .timeout(config.request_timeout)
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()
            .context("failed to build reqwest HTTP client")?;

        let mut base_url = config.base_url;
        if base_url.scheme() != "file" && !base_url.path().ends_with('/') {
            if let Ok(mut segments) = base_url.path_segments_mut() {
                segments.pop_if_empty().push("");
            }
        }

        Ok(Self {
            spawner,
            runtime,
            client,
            base_url,
            referer: config.referer,
            upgrade_to_https: config.upgrade_to_https,
            socket_mode: config.socket_mode,
            extra_allowed_hosts: config.extra_allowed_hosts,
            closed_movie: bridge.begin_movie(),
            scene_layers: Default::default(),
            bridge,
            packet_tap,
            cache,
            patch_manifest,
            sockets,
            logger,
        })
    }

    pub fn sockets(&self) -> &SocketRegistry {
        &self.sockets
    }
}

impl NavigatorBackend for AoqiNavigatorBackend {
    fn navigate_to_url(
        &self,
        url: &str,
        _target: &str,
        vars_method: Option<(NavigationMethod, IndexMap<String, String>)>,
    ) {
        let mut parsed = match self.resolve_url(url) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.logger.log_src(
                    LogLevel::Warn,
                    "navigator",
                    format!("navigate_to_url failed to resolve {url:?}: {err}"),
                );
                return;
            }
        };

        if let Some((_, query_pairs)) = vars_method {
            if !query_pairs.is_empty() {
                let mut pairs = parsed.query_pairs_mut();
                for (k, v) in query_pairs {
                    pairs.append_pair(&k, &v);
                }
            }
        }

        if parsed.scheme().eq_ignore_ascii_case("javascript") {
            self.logger.log_src(
                LogLevel::Debug,
                "navigator",
                "ignored javascript: URL from navigateToURL",
            );
            return;
        }

        let target_url = parsed.to_string();
        let lower = target_url.to_ascii_lowercase();
        let host_lower = parsed
            .host_str()
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();

        if host_lower.contains("qq.com")
            || lower.contains("ptlogin")
            || lower.contains("qqlogin")
        {
            self.bridge
                .call("navToQQLogin", &[HostValue::String(target_url)]);
        } else if lower.contains("login") || lower.contains("oauth") {
            self.bridge
                .call("showWebLogin", &[HostValue::String(target_url)]);
        } else if host_lower.contains("pay.100bt.com") || lower.contains("/pay") {
            self.bridge
                .call("showPayDialog", &[HostValue::String(target_url)]);
        } else {
            self.bridge
                .call("showUrlInGame", &[HostValue::String(target_url)]);
        }
    }

    fn fetch(&self, request: Request) -> OwnedFuture<Box<dyn SuccessResponse>, ErrorResponse> {
        let resolved_url = match self.resolve_url(request.url()) {
            Ok(url) => url,
            Err(err) => return async_return(Err(create_fetch_error(request.url(), err))),
        };

        if resolved_url.scheme() == "file" {
            let response_url = resolved_url.to_string();
            let mut fs_url = resolved_url.clone();
            fs_url.set_query(None);
            let Some(local_path) = fs_url.to_local_file_path() else {
                return async_return(Err(create_specific_fetch_error(
                    "Unable to resolve local file path",
                    &response_url,
                    "",
                )));
            };
            let runtime = self.runtime.clone();
            let manifest = Arc::clone(&self.patch_manifest);
            let logger = self.logger.clone();

            return Box::pin(async move {
                let bytes = spawn_on_tokio(&runtime, async move { tokio::fs::read(local_path).await })
                    .await
                    .map_err(|err| ErrorResponse {
                        url: response_url.clone(),
                        error: LoaderError::FetchError(err.to_string()),
                    })?;

                let served = apply_patch_override(&manifest, &response_url, None, bytes, &logger);
                let resp: Box<dyn SuccessResponse> = Box::new(AoqiSuccessResponse::memory(
                    response_url,
                    served,
                    None,
                    0,
                    false,
                ));
                Ok(resp)
            });
        }

        let closed_movie = (resolved_url.host_str() == Some("aoqi.100bt.com")
            && resolved_url.path().strip_prefix("/play/closed~")
                .and_then(|v| v.strip_suffix(".swf"))
                .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())))
            .then(|| self.closed_movie.clone());
        let requested_url_str = resolved_url.to_string();
        let scene_layers = self.scene_layers.clone();
        let method = request.method();
        let body = request.body().clone();
        let headers = request.headers().clone();

        let client = self.client.clone();
        let runtime = self.runtime.clone();
        let referer = self.referer.clone();
        let bridge = self.bridge.clone();
        let cache = self.cache.clone();
        let manifest = Arc::clone(&self.patch_manifest);
        let logger = self.logger.clone();

        // Non-blocking multi-core cache lookup + network fallback: NEVER block the main
        // UI/render thread on disk I/O or SHA-256 verification during 200-SWF burst loads!
        Box::pin(async move {
            let observe_movie = |data: &[u8]| {
                if let Some(flag) = &closed_movie {
                    if data.len() >= 8 && matches!(&data[..3], b"FWS" | b"CWS" | b"ZWS") {
                        flag.store(true, std::sync::atomic::Ordering::Relaxed);
                        logger.log_src(LogLevel::Info, "availability", "游戏已加载官方休息画面");
                    }
                }
            };
            if method == NavigationMethod::Get && body.is_none() {
                let cache_for_read = cache.clone();
                let url_for_read = requested_url_str.clone();
                let cached = spawn_on_tokio(&runtime, async move {
                    tokio::task::spawn_blocking(move || cache_for_read.get_display_bytes(&url_for_read))
                        .await
                        .ok()
                        .flatten()
                })
                .await;
                if let Some(cached_bytes) = cached {
                    observe_movie(&cached_bytes);
                    let served = apply_patch_override(
                        &manifest,
                        &requested_url_str,
                        None,
                        cached_bytes,
                        &logger,
                    );
                    let served = scene_layers.apply(&runtime, &cache, &logger, &requested_url_str, served).await;
                    let resp: Box<dyn SuccessResponse> = Box::new(AoqiSuccessResponse::memory(
                        requested_url_str,
                        served,
                        None,
                        200,
                        false,
                    ));
                    return Ok(resp);
                }
            }

            let send_url = resolved_url.clone();
            let send_headers = headers;
            let send_referer = referer;
            let send_bridge = bridge;
            let send_body = body.clone();

            let response = spawn_on_tokio(&runtime, async move {
                let mut req_builder = match method {
                    NavigationMethod::Get => client.get(send_url),
                    NavigationMethod::Post => client.post(send_url),
                };

                let mut has_referer = false;
                let mut has_content_type = false;
                let mut caller_cookie: Option<String> = None;

                for (name, val) in send_headers.iter() {
                    if name.eq_ignore_ascii_case("referer") {
                        has_referer = true;
                    } else if name.eq_ignore_ascii_case("content-type") {
                        has_content_type = true;
                    } else if name.eq_ignore_ascii_case("cookie") {
                        caller_cookie = Some(val.clone());
                        continue;
                    }
                    if let (Ok(hn), Ok(hv)) = (
                        HeaderName::from_bytes(name.as_bytes()),
                        HeaderValue::from_str(val),
                    ) {
                        req_builder = req_builder.header(hn, hv);
                    }
                }

                if !has_referer && !send_referer.is_empty() {
                    if let Ok(val) = HeaderValue::from_str(&send_referer) {
                        req_builder = req_builder.header(REFERER, val);
                    }
                }

                // If Flash explicitly provided a Cookie header, merge it with live bridge cookies;
                // otherwise `BridgeCookieStore` automatically injects the live Cookie header.
                if let Some(caller_cookie) = caller_cookie {
                    let merged = match send_bridge.cookie_header() {
                        Some(live) if !live.is_empty() => format!("{live}; {caller_cookie}"),
                        _ => caller_cookie,
                    };
                    if let Ok(val) = HeaderValue::from_str(&merged) {
                        req_builder = req_builder.header(COOKIE, val);
                    }
                }

                if let Some((body_bytes, mime)) = send_body.as_ref() {
                    if !has_content_type && !mime.is_empty() {
                        req_builder = req_builder.header("Content-Type", mime.as_str());
                    }
                    req_builder = req_builder.body(body_bytes.clone());
                }

                req_builder.send().await
            })
            .await
            .map_err(|err| {
                let inner = if err.is_connect() {
                    LoaderError::InvalidDomain(requested_url_str.clone())
                } else {
                    LoaderError::FetchError(err.to_string())
                };
                ErrorResponse {
                    url: requested_url_str.clone(),
                    error: inner,
                }
            })?;

            let final_url = response.url().clone();
            let final_url_str = final_url.to_string();
            let redirected = final_url != resolved_url;
            let status = response.status().as_u16();
            let content_type = response
                .headers()
                .get("Content-Type")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let text_encoding = content_type.as_deref().and_then(get_encoding);
            let content_length = response.content_length();

            if !response.status().is_success() {
                let error = LoaderError::HttpNotOk(
                    format!("Got {}", response.status()),
                    status,
                    redirected,
                    content_length.unwrap_or_default(),
                );
                return Err(ErrorResponse {
                    url: final_url_str,
                    error,
                });
            }

            let should_cache = method == NavigationMethod::Get
                && body.is_none()
                && is_cacheable_get_response(&final_url, content_type.as_deref());
            if !should_cache {
                let host = final_url.host_str().unwrap_or("-");
                let method_str = match method {
                    NavigationMethod::Get => "GET",
                    NavigationMethod::Post => "POST",
                };
                logger.log_src(
                    LogLevel::Debug,
                    "http",
                    format!(
                        "{method_str} {}://{}{} -> HTTP {} (ct={}, len={:?})",
                        final_url.scheme(),
                        host,
                        final_url.path(),
                        status,
                        content_type.as_deref().unwrap_or("-"),
                        content_length
                    ),
                );
            }
            let should_patch_check = method == NavigationMethod::Get
                && body.is_none()
                && manifest_may_match(&manifest, &requested_url_str, &final_url_str);

            if should_cache || should_patch_check {
                let raw_bytes = spawn_on_tokio(&runtime, async move { response.bytes().await })
                    .await
                    .map_err(|err| ErrorResponse {
                        url: final_url_str.clone(),
                        error: LoaderError::FetchError(err.to_string()),
                    })?
                    .to_vec();

                if !redirected { observe_movie(&raw_bytes); }
                if should_cache {
                    // Persist newly downloaded SWFs asynchronously off the hot load path
                    // so Flash receives the response immediately without waiting for disk flush.
                    let cache_bg = cache.clone();
                    let url_bg = requested_url_str.clone();
                    let bytes_bg = raw_bytes.clone();
                    let logger_bg = logger.clone();
                    runtime.spawn_blocking(move || {
                        if let Err(err) = cache_bg.put_bytes(&url_bg, &bytes_bg) {
                            logger_bg.log_src(
                                LogLevel::Debug,
                                "navigator",
                                format!("cache write skipped for {url_bg}: {err}"),
                            );
                        }
                    });
                }

                let served = apply_patch_override(
                    &manifest,
                    &requested_url_str,
                    redirected.then_some(final_url_str.as_str()),
                    raw_bytes,
                    &logger,
                );
                let served = if should_cache && !redirected {
                    scene_layers.apply(&runtime, &cache, &logger, &requested_url_str, served).await
                } else {
                    served
                };
                let resp: Box<dyn SuccessResponse> = Box::new(AoqiSuccessResponse::memory(
                    final_url_str,
                    served,
                    text_encoding,
                    status,
                    redirected,
                ));
                Ok(resp)
            } else {
                let resp: Box<dyn SuccessResponse> = Box::new(AoqiSuccessResponse::network(
                    final_url_str,
                    response,
                    runtime,
                    text_encoding,
                    status,
                    redirected,
                    content_length,
                ));
                Ok(resp)
            }
        })
    }

    fn resolve_url(&self, url: &str) -> Result<Url, ParseError> {
        let joined = match Url::parse(url) {
            Ok(abs) => abs,
            Err(ParseError::RelativeUrlWithoutBase) => self.base_url.join(url)?,
            Err(err) => return Err(err),
        };
        Ok(self.pre_process_url(joined))
    }

    fn spawn_future(&mut self, future: OwnedFuture<(), LoaderError>) {
        let logger = self.logger.clone();
        if let Err(err) = self.spawner.spawn_local(async move {
            if let Err(e) = future.await {
                logger.log_src(LogLevel::Warn, "navigator", format!("async task error: {e}"));
            }
        }) {
            self.logger.log_src(
                LogLevel::Error,
                "navigator",
                format!("failed to spawn local navigator future: {err}"),
            );
        }
    }

    fn pre_process_url(&self, mut url: Url) -> Url {
        if self.upgrade_to_https && url.scheme() == "http" {
            let _ = url.set_scheme("https");
        }
        url
    }

    fn connect_socket(
        &mut self,
        host: String,
        port: u16,
        timeout: Duration,
        handle: SocketHandle,
        receiver: Receiver<Vec<u8>>,
        sender: Sender<SocketAction>,
    ) {
        let allowed = is_allowed_socket_host(&host, port, self.socket_mode, &self.extra_allowed_hosts);
        let packet_tap = self.packet_tap.clone();
        let sockets = self.sockets.clone();
        let logger = self.logger.clone();

        self.runtime.spawn(async move {
            if !allowed {
                logger.log_src(
                    LogLevel::Warn,
                    "socket",
                    format!("blocked socket connection to {host}:{port}"),
                );
                let _ = sender
                    .send(SocketAction::Connect(handle, ConnectionState::Failed))
                    .await;
                return;
            }

            if timeout.is_zero() {
                let _ = sender
                    .send(SocketAction::Connect(handle, ConnectionState::TimedOut))
                    .await;
                return;
            }

            let connect_res = tokio::time::timeout(timeout, TcpStream::connect((host.as_str(), port))).await;
            let mut stream = match connect_res {
                Err(_) => {
                    logger.log_src(
                        LogLevel::Warn,
                        "socket",
                        format!("TCP connect timed out: {host}:{port}"),
                    );
                    let _ = sender
                        .send(SocketAction::Connect(handle, ConnectionState::TimedOut))
                        .await;
                    return;
                }
                Ok(Err(err)) => {
                    logger.log_src(
                        LogLevel::Warn,
                        "socket",
                        format!("TCP connect failed for {host}:{port}: {err}"),
                    );
                    let _ = sender
                        .send(SocketAction::Connect(handle, ConnectionState::Failed))
                        .await;
                    return;
                }
                Ok(Ok(stream)) => stream,
            };

            let _ = stream.set_nodelay(true);

            if sender
                .send(SocketAction::Connect(handle, ConnectionState::Connected))
                .await
                .is_err()
            {
                return;
            }

            let socket_id = NEXT_SOCKET_ID.fetch_add(1, Ordering::Relaxed);
            let (inject_tx, inject_rx) = async_channel::unbounded::<Vec<u8>>();
            sockets.register(socket_id, host.clone(), port, inject_tx);
            logger.log_src(
                LogLevel::Info,
                "socket",
                format!("TCP socket #{socket_id} connected to {host}:{port}"),
            );

            let (mut read_half, mut write_half) = stream.split();
            let tap_in = packet_tap.clone();
            let tap_out = packet_tap.clone();
            let sender_read = sender.clone();
            let sender_write = sender;
            let read_logger = logger.clone();
            let write_logger = logger.clone();
            let read_host = host.clone();
            let write_host = host.clone();

            let read_task = async move {
                let mut buf = [0u8; 8192];
                let mut logged_chunks: u32 = 0;
                loop {
                    match read_half.read(&mut buf).await {
                        Err(e) if e.kind() == ErrorKind::TimedOut => continue,
                        Err(_) | Ok(0) => {
                            let _ = sender_read.send(SocketAction::Close(handle)).await;
                            break;
                        }
                        Ok(n) => {
                            let chunk = buf[..n].to_vec();
                            let decoded = tap_in.feed_inbound(&chunk);
                            if logged_chunks < 6 {
                                logged_chunks += 1;
                                read_logger.log_src(
                                    LogLevel::Debug,
                                    "socket",
                                    format!(
                                        "socket #{socket_id} ({read_host}:{port}) IN chunk #{logged_chunks}: {} bytes, nul={}, decoded_xt={}, head12={}",
                                        chunk.len(),
                                        chunk.contains(&0),
                                        decoded.len(),
                                        hex_preview_12(&chunk)
                                    ),
                                );
                            }
                            if sender_read
                                .send(SocketAction::Data(handle, chunk))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            };

            let write_task = async move {
                let mut pending: Vec<u8> = Vec::new();
                let mut logged_chunks: u32 = 0;
                let mut log_out_chunk = |bytes: &[u8], decoded_len: usize| {
                    if logged_chunks < 20 {
                        logged_chunks += 1;
                        write_logger.log_src(
                            LogLevel::Debug,
                            "socket",
                            format!(
                                "socket #{socket_id} ({write_host}:{port}) OUT chunk #{logged_chunks}: {} bytes, nul={}, decoded_xt={}, head12={}",
                                bytes.len(),
                                bytes.contains(&0),
                                decoded_len,
                                hex_preview_12(bytes)
                            ),
                        );
                    }
                };
                loop {
                    let flash_closed = loop {
                        match receiver.try_recv() {
                            Ok(bytes) => {
                                let decoded = tap_out.feed_outbound(&bytes);
                                log_out_chunk(&bytes, decoded.len());
                                pending.extend_from_slice(&bytes);
                            }
                            Err(TryRecvError::Empty) => break false,
                            Err(TryRecvError::Closed) => break true,
                        }
                    };

                    while let Ok(bytes) = inject_rx.try_recv() {
                        let decoded = tap_out.feed_outbound(&bytes);
                        log_out_chunk(&bytes, decoded.len());
                        pending.extend_from_slice(&bytes);
                    }

                    if !pending.is_empty() {
                        match write_half.write(&pending).await {
                            Err(e) if e.kind() == ErrorKind::TimedOut => continue,
                            Err(_) => {
                                let _ = sender_write.send(SocketAction::Close(handle)).await;
                                return;
                            }
                            Ok(0) => {
                                let _ = sender_write.send(SocketAction::Close(handle)).await;
                                return;
                            }
                            Ok(written) => {
                                pending.drain(..written);
                            }
                        }
                    } else if flash_closed {
                        return;
                    } else {
                        tokio::select! {
                            res = receiver.recv() => {
                                match res {
                                    Ok(bytes) => {
                                        let decoded = tap_out.feed_outbound(&bytes);
                                        log_out_chunk(&bytes, decoded.len());
                                        pending.extend_from_slice(&bytes);
                                    }
                                    Err(_) => return,
                                }
                            }
                            res = inject_rx.recv() => {
                                if let Ok(bytes) = res {
                                    let decoded = tap_out.feed_outbound(&bytes);
                                    log_out_chunk(&bytes, decoded.len());
                                    pending.extend_from_slice(&bytes);
                                }
                            }
                        }
                    }
                }
            };

            tokio::select! {
                _ = read_task => {},
                _ = write_task => {},
            }

            let _ = stream.shutdown().await;
            let remaining = sockets.unregister(socket_id);
            if remaining == 0 {
                packet_tap.reset_streams();
            }
            logger.log_src(
                LogLevel::Info,
                "socket",
                format!("TCP socket #{socket_id} ({host}:{port}) closed"),
            );
        });
    }
}

enum ResponseStorage {
    Memory {
        data: Vec<u8>,
        cursor: usize,
    },
    Network {
        response: Arc<Mutex<Option<reqwest::Response>>>,
        runtime: tokio::runtime::Handle,
        content_length: Option<u64>,
    },
}

struct AoqiSuccessResponse {
    url: String,
    storage: ResponseStorage,
    text_encoding: Option<&'static Encoding>,
    status: u16,
    redirected: bool,
}

impl AoqiSuccessResponse {
    fn memory(
        url: String,
        data: Vec<u8>,
        text_encoding: Option<&'static Encoding>,
        status: u16,
        redirected: bool,
    ) -> Self {
        Self {
            url,
            storage: ResponseStorage::Memory { data, cursor: 0 },
            text_encoding,
            status,
            redirected,
        }
    }

    fn network(
        url: String,
        response: reqwest::Response,
        runtime: tokio::runtime::Handle,
        text_encoding: Option<&'static Encoding>,
        status: u16,
        redirected: bool,
        content_length: Option<u64>,
    ) -> Self {
        Self {
            url,
            storage: ResponseStorage::Network {
                response: Arc::new(Mutex::new(Some(response))),
                runtime,
                content_length,
            },
            text_encoding,
            status,
            redirected,
        }
    }
}

impl SuccessResponse for AoqiSuccessResponse {
    fn url(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.url)
    }

    fn set_url(&mut self, url: String) {
        self.url = url;
    }

    fn body(self: Box<Self>) -> OwnedFuture<Vec<u8>, LoaderError> {
        match self.storage {
            ResponseStorage::Memory { data, .. } => Box::pin(async move { Ok(data) }),
            ResponseStorage::Network {
                response, runtime, ..
            } => Box::pin(async move {
                let maybe_resp = response.lock().unwrap_or_else(|e| e.into_inner()).take();
                let Some(resp) = maybe_resp else {
                    return Err(LoaderError::FetchError(
                        "response body was already consumed".to_owned(),
                    ));
                };
                let bytes = spawn_on_tokio(&runtime, async move { resp.bytes().await })
                    .await
                    .map_err(|e| LoaderError::FetchError(e.to_string()))?;
                Ok(bytes.to_vec())
            }),
        }
    }

    fn text_encoding(&self) -> Option<&'static Encoding> {
        self.text_encoding
    }

    fn status(&self) -> u16 {
        self.status
    }

    fn redirected(&self) -> bool {
        self.redirected
    }

    fn next_chunk(&mut self) -> OwnedFuture<Option<Vec<u8>>, LoaderError> {
        match &mut self.storage {
            ResponseStorage::Memory { data, cursor } => {
                if *cursor >= data.len() {
                    return Box::pin(async { Ok(None) });
                }
                let end = (*cursor + MEMORY_CHUNK_SIZE).min(data.len());
                let chunk = data[*cursor..end].to_vec();
                *cursor = end;
                Box::pin(async move { Ok(Some(chunk)) })
            }
            ResponseStorage::Network {
                response, runtime, ..
            } => {
                let response = Arc::clone(response);
                let runtime = runtime.clone();
                Box::pin(async move {
                    let mut resp = match response.lock().unwrap_or_else(|e| e.into_inner()).take() {
                        Some(r) => r,
                        None => return Ok(None),
                    };

                    let (resp_back, chunk_res) = spawn_on_tokio(&runtime, async move {
                        let res = resp.chunk().await;
                        (resp, res)
                    })
                    .await;

                    match chunk_res {
                        Ok(Some(bytes)) => {
                            *response.lock().unwrap_or_else(|e| e.into_inner()) = Some(resp_back);
                            Ok(Some(bytes.to_vec()))
                        }
                        Ok(None) => Ok(None),
                        Err(e) => Err(LoaderError::FetchError(e.to_string())),
                    }
                })
            }
        }
    }

    fn expected_length(&self) -> Result<Option<u64>, LoaderError> {
        match &self.storage {
            ResponseStorage::Memory { data, .. } => Ok(Some(data.len() as u64)),
            ResponseStorage::Network { content_length, .. } => Ok(*content_length),
        }
    }
}

fn hex_preview_12(bytes: &[u8]) -> String {
    let take = bytes.len().min(12);
    let mut out = String::with_capacity(take * 3);
    for (idx, b) in bytes[..take].iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Runs a `Send` async future on the provided Tokio runtime and awaits its
/// result safely from any executor (including `!Send` `futures::executor::LocalPool`).
async fn spawn_on_tokio<F>(runtime: &tokio::runtime::Handle, future: F) -> F::Output
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    runtime.spawn(async move {
        let _ = tx.send(future.await);
    });
    rx.await
        .expect("tokio worker task should deliver oneshot response")
}

fn manifest_may_match(
    manifest: &Arc<RwLock<PatchManifest>>,
    requested_url: &str,
    final_url: &str,
) -> bool {
    let guard = manifest.read().unwrap_or_else(|e| e.into_inner());
    guard.entries().iter().any(|entry| {
        entry.enabled
            && (aoqi_compat::glob_match(&entry.url_glob, requested_url)
                || aoqi_compat::glob_match(&entry.url_glob, final_url))
    })
}

fn apply_patch_override(
    manifest: &Arc<RwLock<PatchManifest>>,
    requested_url: &str,
    final_url: Option<&str>,
    source_bytes: Vec<u8>,
    logger: &Logger,
) -> Vec<u8> {
    let guard = manifest.read().unwrap_or_else(|e| e.into_inner());
    if guard.entries().is_empty() {
        return source_bytes;
    }

    let (status, maybe_override) = {
        let primary = guard.resolve_override_bytes(requested_url, &source_bytes);
        if !matches!(primary.0, PatchVerifyStatus::NoMatch) {
            primary
        } else if let Some(final_url) = final_url {
            guard.resolve_override_bytes(final_url, &source_bytes)
        } else {
            primary
        }
    };

    match status {
        PatchVerifyStatus::Verified { entry_id, .. } => {
            if let Some(override_bytes) = maybe_override {
                logger.log_src(
                    LogLevel::Info,
                    "patch_manifest",
                    format!("applied SHA-256 verified override '{entry_id}' for {requested_url}"),
                );
                return override_bytes;
            }
        }
        PatchVerifyStatus::HashMismatchDegraded {
            entry_id,
            expected_sha256,
            actual_sha256,
        } => {
            logger.log_src(
                LogLevel::Warn,
                "patch_manifest",
                format!(
                    "patch '{entry_id}' degraded (upstream hash changed: expected {expected_sha256}, got {actual_sha256}); serving upstream bytes"
                ),
            );
        }
        PatchVerifyStatus::Missing {
            entry_id, reason, ..
        } => {
            logger.log_src(
                LogLevel::Warn,
                "patch_manifest",
                format!("patch '{entry_id}' unavailable ({reason}); serving upstream bytes"),
            );
        }
        PatchVerifyStatus::NoMatch => {}
    }

    source_bytes
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;

    use aoqi_compat::{sha256_hex, HostAction};
    use aoqi_protocol::PacketDirection;
    use futures::executor::LocalPool;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    struct TempNavDir(PathBuf);

    impl TempNavDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(1);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "aoqi_engine_nav_{tag}_{}_{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp nav dir");
            Self(path)
        }
    }

    impl Drop for TempNavDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn build_test_navigator(
        dir: &TempNavDir,
        base_url: &str,
        manifest: PatchManifest,
    ) -> (
        tokio::runtime::Runtime,
        LocalPool,
        AoqiNavigatorBackend,
        AoqiHostBridge,
        AssetCache,
        PacketTap,
    ) {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let pool = LocalPool::new();
        let cache = AssetCache::open(dir.0.join("cache"), 16 * 1024 * 1024).unwrap();
        let logger = Logger::in_memory();
        let bridge = AoqiHostBridge::new(cache.clone(), logger.clone());
        let tap = PacketTap::new();
        let config = AoqiNavigatorConfig::new(
            Url::parse(base_url).unwrap(),
            "http://aoqi.100bt.com/play/play.html",
        );
        let nav = AoqiNavigatorBackend::new(
            config,
            pool.spawner(),
            rt.handle().clone(),
            bridge.clone(),
            tap.clone(),
            cache.clone(),
            Arc::new(RwLock::new(manifest)),
            SocketRegistry::new(),
            logger,
        )
        .unwrap();
        (rt, pool, nav, bridge, cache, tap)
    }

    #[test]
    #[ignore = "reads current official SWFs and H5 artwork over HTTPS, no account or socket"]
    fn official_scene_layers_round_trip() {
        use ruffle_core::swf::{decompress_swf, parse_swf, Tag};
        let dir = TempNavDir::new("scene");
        let (_rt, mut pool, nav, _, cache, _) =
            build_test_navigator(&dir, "https://aoqi.100bt.com/play/", PatchManifest::empty());
        let path = dir.0.join("scene.png");
        image::RgbImage::new(1200, 700).save(&path).unwrap();
        let mut fetch = |url: &str| {
            let resp = pool.run_until(nav.fetch(Request::get(url.to_owned())))
                .unwrap_or_else(|e| panic!("fetch failed for {}: {}", e.url, e.error));
            pool.run_until(resp.body()).unwrap()
        };
        for resource in [
            "battlebg/default~2000",
            "battlebg/superbaihuround~2000",
            "battlebackground/bg_2~2026121031983173",
            "battlebackground/bg_15~2025032744251834",
            "battlebackground/bg_16~2025032744251834",
            "battlebackground/bg_22~2025080836280024",
            "battlebackground/bg_23~2025082819978950",
            "peticon/peticon6986~2000",
            "peticon/peticon7075~2000",
            "peticon/peticon4691~2025060596869460",
            "peticon/peticon7327~2000",
            "peticon/peticon6505001~2000",
        ] {
            let url = format!("https://aoqi.100bt.com/play/{resource}.swf");
            cache.set_scene_layers(true, path.to_string_lossy().into());
            let replaced = fetch(&url);
            let original = cache.get_bytes(&url).expect("unmodified HTTP asset");
            let before = decompress_swf(&original[..]).unwrap();
            let after = decompress_swf(&replaced[..]).unwrap();
            let original_tags = parse_swf(&before).unwrap().tags;
            let changed_tags = parse_swf(&after).unwrap().tags;
            assert_eq!(original_tags.len(), changed_tags.len());
            let mut changed = 0;
            for (a, b) in original_tags.iter().zip(&changed_tags) {
                if a == b { continue; }
                match (a, b) {
                    (Tag::DefineBitsJpeg3(old), Tag::DefineBitsJpeg2 {id, jpeg_data}) => {
                        assert!(resource.starts_with("peticon/"));
                        assert_eq!(old.id, *id);
                        assert!(jpeg_data.starts_with(b"\x89PNG"));
                        let img = ruffle_render::utils::decode_define_bits_jpeg(jpeg_data, None, None).unwrap();
                        assert_eq!((img.width(), img.height()), (960, 480));
                        changed += 1;
                    }
                    (Tag::DefineBits {id, ..} | Tag::DefineBitsJpeg2 {id, ..}, Tag::DefineBitsJpeg2 {id: new_id, jpeg_data}) => {
                        assert_eq!(id, new_id);
                        let img = ruffle_render::utils::decode_define_bits_jpeg(jpeg_data, None, None).unwrap();
                        println!("{resource} bitmap #{id} {}×{}", img.width(), img.height());
                        if resource.starts_with("battle") {
                            assert_eq!((img.width(), img.height()), (1200, 700));
                        } else {
                            assert!(jpeg_data.starts_with(b"\x89PNG"));
                        }
                        changed += 1;
                    }
                    (Tag::DefineBitsJpeg3(a), Tag::DefineBitsJpeg3(b)) => {
                        assert_eq!(a.id, b.id);
                        assert!(a.alpha_data == b.alpha_data);
                        let img = ruffle_render::utils::decode_define_bits_jpeg(b.data, Some(b.alpha_data), None).unwrap();
                        println!("{resource} masked bitmap #{} {}×{}", b.id, img.width(), img.height());
                        changed += 1;
                    }
                    (Tag::DefineShape(a), Tag::DefineShape(b)) => {
                        assert_eq!(a.id, b.id);
                        assert_eq!(a.shape_bounds, b.shape_bounds);
                        assert_eq!(a.shape, b.shape);
                    }
                    _ => panic!("unexpected change to an unrelated SWF tag"),
                }
            }
            assert_eq!(changed, 1, "{resource} {:?}", nav.logger.recent_lines());
            assert!(fetch(&url) == replaced, "warm cache result changed");
            if resource.starts_with("battle") {
                cache.set_scene_layers(false, dir.0.join("gone.png").to_string_lossy().into());
                assert!(fetch(&url) == original, "missing image must fall back to the SWF");
            }
            cache.set_scene_layers(false, String::new());
            assert!(fetch(&url) == original, "restore must serve the authentic SWF");
        }
    }

    #[test]
    fn socket_host_allowlist_covers_aoqi_domains_and_loopback() {
        let extra = HashSet::from(["custom.example.com:9000".to_owned()]);
        assert!(is_allowed_socket_host(
            "s1.aoqi.100bt.com",
            8080,
            SocketMode::Ask,
            &extra
        ));
        assert!(is_allowed_socket_host(
            "9aoqi.com",
            443,
            SocketMode::Ask,
            &extra
        ));
        assert!(is_allowed_socket_host(
            "game.a0bi.com",
            9339,
            SocketMode::Ask,
            &extra
        ));
        assert!(is_allowed_socket_host(
            "cdn.pjx.com",
            80,
            SocketMode::Ask,
            &extra
        ));
        assert!(is_allowed_socket_host(
            "127.0.0.1",
            12345,
            SocketMode::Ask,
            &extra
        ));
        assert!(is_allowed_socket_host(
            "custom.example.com",
            9000,
            SocketMode::Ask,
            &extra
        ));
        assert!(!is_allowed_socket_host(
            "evil100bt.com",
            80,
            SocketMode::Ask,
            &extra
        ));
        assert!(is_allowed_socket_host(
            "113.108.1.2",
            9001,
            SocketMode::Allow,
            &extra
        ));
        assert!(!is_allowed_socket_host(
            "aoqi.100bt.com",
            80,
            SocketMode::Deny,
            &extra
        ));
    }

    #[test]
    fn fetch_injects_referer_and_live_cookies_caches_swf_and_applies_verified_patch() {
        let dir = TempNavDir::new("http_cache_cookie");
        let original_swf = b"FWS\x0aoriginal-test-swf-bytes".to_vec();
        let patched_swf = b"FWS\x0apatched-compat-swf-bytes".to_vec();
        std::fs::write(dir.0.join("patched.swf"), &patched_swf).unwrap();

        let manifest = PatchManifest::from_json_str(
            &serde_json::json!({
                "version": 1,
                "patches": [{
                    "id": "local-test-patch",
                    "url_glob": "*/patched.swf",
                    "expected_source_sha256": sha256_hex(&original_swf),
                    "override_file": "patched.swf"
                }]
            })
            .to_string(),
            &dir.0,
        )
        .unwrap();

        let (rt, mut pool, nav, bridge, cache, _tap) =
            build_test_navigator(&dir, "http://127.0.0.1/", manifest);

        bridge.set_cookie("btst_uuid", "uuid-abc");
        bridge.set_cookie("btst_f_sessionstr", "sess-xyz");

        // Spin up a local one-request HTTP server that records the raw request headers.
        let captured_headers = Arc::new(Mutex::new(String::new()));
        let captured_clone = Arc::clone(&captured_headers);
        let payload_for_server = original_swf.clone();

        let addr = rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap();
                *captured_clone.lock().unwrap() = String::from_utf8_lossy(&buf[..n]).into_owned();

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/x-shockwave-flash\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload_for_server.len()
                );
                stream.write_all(resp.as_bytes()).await.unwrap();
                stream.write_all(&payload_for_server).await.unwrap();
                let _ = stream.shutdown().await;
            });
            addr
        });

        // 1. First fetch hits the local HTTP server, injects Referer + live Cookie,
        //    caches authentic upstream bytes, and serves the SHA-256 verified override!
        let url = format!("http://{addr}/patched.swf");
        let resp = pool
            .run_until(nav.fetch(Request::get(url.clone())))
            .unwrap_or_else(|e| panic!("fetch failed for {}: {}", e.url, e.error));
        let body = pool.run_until(resp.body()).unwrap();
        assert_eq!(body, patched_swf);

        let raw_req = captured_headers.lock().unwrap().to_ascii_lowercase();
        assert!(
            raw_req.contains("referer: http://aoqi.100bt.com/play/play.html"),
            "missing referer in request: {raw_req}"
        );
        assert!(
            raw_req.contains("cookie:")
                && raw_req.contains("btst_uuid=uuid-abc")
                && raw_req.contains("btst_f_sessionstr=sess-xyz"),
            "missing live cookies in request: {raw_req}"
        );

        // Upstream authentic bytes are stored in AssetCache.
        assert_eq!(cache.get_bytes(&url).as_deref(), Some(original_swf.as_slice()));

        // 2. Second fetch hits AssetCache directly (server already closed!) and still applies patch.
        let hits_before = cache.stats().hits;
        let resp2 = pool
            .run_until(nav.fetch(Request::get(url)))
            .unwrap_or_else(|e| panic!("cached fetch failed for {}: {}", e.url, e.error));
        let body2 = pool.run_until(resp2.body()).unwrap();
        assert_eq!(body2, patched_swf);
        assert!(cache.stats().hits > hits_before);
    }

    #[test]
    fn cacheable_url_classification_and_bridge_set_cookie_sync() {
        assert!(is_cacheable_get_response(
            &Url::parse("http://aoqi.100bt.com/play/start~20260618.swf?v=2").unwrap(),
            None
        ));
        assert!(is_cacheable_get_response(
            &Url::parse("http://aoqi.100bt.com/play/config/pets.xml").unwrap(),
            Some("text/xml; charset=utf-8")
        ));
        assert!(!is_cacheable_get_response(
            &Url::parse("http://aoqi.100bt.com/api/login").unwrap(),
            Some("application/json")
        ));
        assert!(!is_cacheable_get_response(
            &Url::parse("http://aoqi.100bt.com/check.php?uid=1").unwrap(),
            Some("text/plain")
        ));

        let dir = TempNavDir::new("cookie_store");
        let cache = AssetCache::open(dir.0.join("cache"), 4 * 1024 * 1024).unwrap();
        let bridge = AoqiHostBridge::new(cache, Logger::in_memory());
        let store = BridgeCookieStore {
            bridge: bridge.clone(),
        };
        let url = Url::parse("http://aoqi.100bt.com/play/").unwrap();
        let h1 = HeaderValue::from_static("btst_uuid=u123; Path=/; HttpOnly");
        let h2 = HeaderValue::from_static("temp_flag=1; Path=/");
        let headers = [h1, h2];
        let mut iter = headers.iter();
        store.set_cookies(&mut iter, &url);
        assert_eq!(bridge.get_cookie("btst_uuid").as_deref(), Some("u123"));
        assert_eq!(bridge.get_cookie("temp_flag").as_deref(), Some("1"));

        let cookie_hdr = store.cookies(&url).unwrap();
        let hdr_str = cookie_hdr.to_str().unwrap();
        assert!(hdr_str.contains("btst_uuid=u123"));
        assert!(hdr_str.contains("temp_flag=1"));

        let expire = HeaderValue::from_static("temp_flag=; Max-Age=0; Path=/");
        let mut expire_iter = std::iter::once(&expire);
        store.set_cookies(&mut expire_iter, &url);
        assert_eq!(bridge.get_cookie("temp_flag"), None);
    }

    #[test]
    fn connect_socket_taps_inbound_and_outbound_and_supports_xt_injection() {
        let dir = TempNavDir::new("socket_tap");
        let (rt, _pool, mut nav, _bridge, _cache, tap) =
            build_test_navigator(&dir, "http://aoqi.100bt.com/play/", PatchManifest::empty());

        let (server_seen_tx, server_seen_rx) = std::sync::mpsc::channel::<String>();
        let addr = rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                // Send an inbound SmartFox frame to client.
                stream
                    .write_all(b"%xt%TaskExtension%6_4%1%{\"ok\":true}%\0")
                    .await
                    .unwrap();

                let mut buf = [0u8; 4096];
                let mut collected = Vec::new();
                while let Ok(n) = stream.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    collected.extend_from_slice(&buf[..n]);
                    if collected.iter().filter(|&&b| b == 0).count() >= 2 {
                        break;
                    }
                }
                let _ = server_seen_tx.send(String::from_utf8_lossy(&collected).into_owned());
            });
            addr
        });

        let (flash_tx, flash_rx) = async_channel::unbounded();
        let (action_tx, action_rx) = async_channel::unbounded();

        nav.connect_socket(
            addr.ip().to_string(),
            addr.port(),
            Duration::from_secs(3),
            SocketHandle::default(),
            flash_rx,
            action_tx,
        );

        rt.block_on(async {
            let first = tokio::time::timeout(Duration::from_secs(3), action_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                first,
                SocketAction::Connect(SocketHandle::default(), ConnectionState::Connected)
            );

            let second = tokio::time::timeout(Duration::from_secs(3), action_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(second, SocketAction::Data(_, _)));

            // 1. Outbound packet from Flash SWF
            flash_tx
                .send(b"%xt%MailBoxExtension%62_1%-1%\0".to_vec())
                .await
                .unwrap();

            // 2. Host-injected Xt packet via SocketRegistry::send_xt
            nav.sockets()
                .send_xt("TaskExtension", "6_0", -1, &serde_json::json!({"step": 1}))
                .unwrap();
        });

        let server_payload = server_seen_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("server should receive both outbound frames");
        assert!(server_payload.contains("%xt%MailBoxExtension%62_1%-1%"));
        assert!(server_payload.contains("TaskExtension"));
        assert!(server_payload.contains("6_0"));

        drop(flash_tx);

        // Verify PacketTap captured inbound + both outbound packets!
        let packets = tap.recent_packets();
        assert!(packets
            .iter()
            .any(|p| p.direction == PacketDirection::Inbound && p.cmd == "6_4"));
        assert!(packets
            .iter()
            .any(|p| p.direction == PacketDirection::Outbound && p.cmd == "62_1"));
        assert!(packets
            .iter()
            .any(|p| p.direction == PacketDirection::Outbound && p.cmd == "6_0"));
    }

    #[test]
    fn navigate_to_url_routes_into_host_bridge_actions() {
        let dir = TempNavDir::new("nav_routes");
        let (_rt, _pool, nav, bridge, _cache, _tap) =
            build_test_navigator(&dir, "http://aoqi.100bt.com/play/", PatchManifest::empty());

        nav.navigate_to_url("https://graph.qq.com/oauth2.0/authorize?client_id=1", "_blank", None);
        nav.navigate_to_url("https://pay.100bt.com/charge", "_blank", None);
        nav.navigate_to_url("http://www.9aoqi.com/news.html", "_blank", None);
        nav.navigate_to_url("javascript:alert(1)", "_self", None);

        let actions = bridge.drain_actions();
        assert_eq!(actions.len(), 3);
        assert!(matches!(
            &actions[0],
            HostAction::OpenWebLogin { kind, .. } if kind == "qq"
        ));
        assert!(matches!(
            &actions[1],
            HostAction::OpenExternalOverlay { kind, .. } if kind == "pay"
        ));
        assert!(matches!(
            &actions[2],
            HostAction::OpenExternalOverlay { kind, .. } if kind == "in_game_url"
        ));
    }
}
