//! Privacy-first, DPAPI-encrypted cookie jar for Baitian / Aoqi Legend sessions.
//!
//! - Plaintext cookies are **never** written to disk.
//! - Cookie values are **never** emitted in `Debug`, `Display`, or errors.
//! - Sensitive plaintext buffers are scrubbed with volatile writes before drop.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{compiler_fence, AtomicU64, Ordering};

use aoqi_config::RuntimePaths;
use aoqi_protocol::LoginSessionCookie;
use serde::{Deserialize, Serialize};
use url::{form_urlencoded, Url};

use crate::error::AuthError;

/// Standard filename for per-account encrypted session storage.
pub const SESSION_FILE_NAME: &str = "session.dpapi";

/// Constant application-scoped DPAPI additional entropy salt.
const DPAPI_ENTROPY_SALT: &[u8] = b"rustAOQI.aoqi-auth.CookieJarStore.v1";

/// Current persisted session schema version.
const PERSISTED_SESSION_VERSION: u32 = 1;

/// Baitian / Aoqi Legend session cookies that prove an active authenticated session.
const BAITIAN_SESSION_COOKIES: &[&str] = &[
    "game_auth_sid",
    "his_auth_sid",
    "game_auth_web_login_sid",
    "btst_f_sessionstr",
    "btst_uuid",
    "aq_qq_login_sid",
];

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Returns `<account_profile_dir>/session.dpapi`.
pub fn session_file_path(account_profile_dir: &Path) -> PathBuf {
    account_profile_dir.join(SESSION_FILE_NAME)
}

/// Returns `data/profiles/<sanitized_account_id>/session.dpapi` for the given runtime layout.
pub fn account_session_path(paths: &RuntimePaths, account_id: &str) -> PathBuf {
    session_file_path(&paths.account_profile_dir(account_id))
}

#[derive(Serialize, Deserialize)]
struct PersistedSession {
    version: u32,
    cookies: Vec<LoginSessionCookie>,
}

#[derive(Serialize)]
struct PersistedSessionRef<'a> {
    version: u32,
    cookies: &'a [LoginSessionCookie],
}

/// Overwrites `buf` with zeroes using volatile writes so the compiler cannot elide scrubbing.
pub(crate) fn scrub_bytes(buf: &mut [u8]) {
    for byte in buf.iter_mut() {
        // SAFETY: `byte` is a valid, aligned, uniquely borrowed mutable reference.
        unsafe {
            std::ptr::write_volatile(byte as *mut u8, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

/// Scrubs the backing bytes of a `String` before clearing it.
pub(crate) fn scrub_string(s: &mut String) {
    // SAFETY: Writing all 0x00 bytes produces valid UTF-8 (ASCII NULs), and we
    // immediately clear the string afterward.
    unsafe {
        scrub_bytes(s.as_bytes_mut());
    }
    s.clear();
}

/// Scrubs sensitive values from a slice of cookies.
pub(crate) fn scrub_cookies(cookies: &mut [LoginSessionCookie]) {
    for cookie in cookies.iter_mut() {
        scrub_string(&mut cookie.value);
    }
}

/// In-memory cookie jar with DPAPI-encrypted per-account persistence.
#[derive(Clone, Default)]
pub struct CookieJarStore {
    cookies: Vec<LoginSessionCookie>,
}

impl fmt::Debug for CookieJarStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let entries: Vec<String> = self
            .cookies
            .iter()
            .map(|c| format!("{}@{}{} (<redacted>)", c.name, c.domain, c.path))
            .collect();
        f.debug_struct("CookieJarStore")
            .field("count", &self.cookies.len())
            .field("cookies", &entries)
            .finish()
    }
}

impl Drop for CookieJarStore {
    fn drop(&mut self) {
        scrub_cookies(&mut self.cookies);
    }
}

impl CookieJarStore {
    /// Creates an empty in-memory cookie jar.
    pub fn new() -> Self {
        Self {
            cookies: Vec::new(),
        }
    }

    /// Loads cookies from a DPAPI-encrypted file at `path`.
    ///
    /// Returns an empty [`CookieJarStore`] cleanly if `path` does not exist.
    pub fn load_encrypted(path: &Path) -> Result<Self, AuthError> {
        let ciphertext = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::new()),
            Err(err) => return Err(AuthError::Io(err)),
        };

        if ciphertext.is_empty() {
            return Err(AuthError::Crypto("encrypted session file is empty".to_owned()));
        }

        let mut plaintext = aoqi_win32::dpapi_decrypt(&ciphertext, DPAPI_ENTROPY_SALT)
            .map_err(|err| AuthError::Crypto(format!("DPAPI decrypt failed: {err}")))?;

        let parsed: Result<PersistedSession, serde_json::Error> =
            serde_json::from_slice(&plaintext);
        scrub_bytes(&mut plaintext);

        let persisted = parsed?;
        if persisted.version != PERSISTED_SESSION_VERSION {
            return Err(AuthError::Crypto(format!(
                "unsupported encrypted session schema version {}",
                persisted.version
            )));
        }

        let mut jar = Self::new();
        for cookie in persisted.cookies {
            jar.set_cookie(cookie);
        }
        Ok(jar)
    }

    /// Atomically persists the cookie jar to `path` using Windows DPAPI encryption.
    ///
    /// Plaintext cookie data never touches disk; only ciphertext is written to a
    /// sibling temporary file and atomically renamed into place.
    pub fn save_encrypted(&self, path: &Path) -> Result<(), AuthError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let payload = PersistedSessionRef {
            version: PERSISTED_SESSION_VERSION,
            cookies: &self.cookies,
        };
        let mut plaintext = serde_json::to_vec(&payload)?;
        let encrypt_result = aoqi_win32::dpapi_encrypt(&plaintext, DPAPI_ENTROPY_SALT);
        scrub_bytes(&mut plaintext);

        let ciphertext =
            encrypt_result.map_err(|err| AuthError::Crypto(format!("DPAPI encrypt failed: {err}")))?;

        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(SESSION_FILE_NAME);
        let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".{file_name}.{}.{seq}.tmp", std::process::id());
        let tmp_path = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
            _ => PathBuf::from(tmp_name),
        };

        let write_result = (|| -> io::Result<()> {
            let mut file = File::create(&tmp_path)?;
            file.write_all(&ciphertext)?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(AuthError::Io(err));
        }

        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(AuthError::Io(err));
        }

        Ok(())
    }

    /// Scrubs all in-memory cookies and removes the encrypted session file at `path`.
    pub fn clear_and_delete(&mut self, path: &Path) -> Result<(), AuthError> {
        scrub_cookies(&mut self.cookies);
        self.cookies.clear();
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(AuthError::Io(err)),
        }
    }

    /// Returns the number of cookies currently stored.
    pub fn len(&self) -> usize {
        self.cookies.len()
    }

    /// Returns `true` if the jar contains no cookies.
    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }

    /// Looks up a cookie value by exact cookie name.
    pub fn get_cookie(&self, name: &str) -> Option<&str> {
        self.cookies
            .iter()
            .find(|c| c.name == name && !c.value.is_empty())
            .or_else(|| self.cookies.iter().find(|c| c.name == name))
            .map(|c| c.value.as_str())
    }

    /// Upserts a cookie keyed by `(name, domain [ASCII case-insensitive], path)`.
    pub fn set_cookie(&mut self, mut cookie: LoginSessionCookie) {
        cookie.name = cookie.name.trim().to_owned();
        if cookie.name.is_empty() {
            scrub_string(&mut cookie.value);
            return;
        }
        cookie.domain = cookie.domain.trim().to_ascii_lowercase();
        let trimmed_path = cookie.path.trim();
        cookie.path = if trimmed_path.is_empty() {
            "/".to_owned()
        } else {
            trimmed_path.to_owned()
        };

        if let Some(existing) = self.cookies.iter_mut().find(|c| {
            c.name == cookie.name
                && c.domain.eq_ignore_ascii_case(&cookie.domain)
                && c.path == cookie.path
        }) {
            scrub_string(&mut existing.value);
            existing.value = cookie.value;
            existing.domain = cookie.domain;
            existing.path = cookie.path;
        } else {
            self.cookies.push(cookie);
        }
    }

    /// Convenience upsert for a root-path (`"/"`) cookie.
    pub fn set_cookie_kv(&mut self, name: &str, value: &str, domain: &str) {
        self.set_cookie(LoginSessionCookie {
            name: name.to_owned(),
            value: value.to_owned(),
            domain: domain.to_owned(),
            path: "/".to_owned(),
        });
    }

    /// Merges an iterator of cookies into this jar via [`Self::set_cookie`].
    pub fn merge_cookies(&mut self, cookies: impl IntoIterator<Item = LoginSessionCookie>) {
        for cookie in cookies {
            self.set_cookie(cookie);
        }
    }

    /// Removes all cookies with the given `name`, scrubbing their values first.
    pub fn delete_cookie(&mut self, name: &str) {
        for cookie in self.cookies.iter_mut() {
            if cookie.name == name {
                scrub_string(&mut cookie.value);
            }
        }
        self.cookies.retain(|c| c.name != name);
    }

    /// Returns a slice of all cookies stored in the jar.
    pub fn all_cookies(&self) -> &[LoginSessionCookie] {
        &self.cookies
    }

    /// Returns `true` when at least one non-empty Baitian session cookie
    /// (`btst_f_sessionstr`, `btst_uuid`, or `aq_qq_login_sid`) is present.
    pub fn has_baitian_session(&self) -> bool {
        self.cookies.iter().any(|c| {
            BAITIAN_SESSION_COOKIES.contains(&c.name.as_str()) && !c.value.trim().is_empty()
        })
    }

    /// Builds an HTTP `Cookie` request header (`k1=v1; k2=v2`) containing all
    /// cookies matching `raw_url`'s host and path.
    ///
    /// Returns `None` if `raw_url` is invalid or no cookies match.
    pub fn cookie_header_for_url(&self, raw_url: &str) -> Option<String> {
        let parsed = Url::parse(raw_url).ok()?;
        let host = parsed.host_str()?.to_ascii_lowercase();
        let req_path = parsed.path();

        let mut matched: Vec<(usize, &LoginSessionCookie)> = self
            .cookies
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                !c.name.is_empty()
                    && domain_matches(&c.domain, &host)
                    && path_matches(&c.path, req_path)
            })
            .collect();

        if matched.is_empty() {
            return None;
        }

        // RFC 6265 §5.4: longest path first, then most specific domain, then insertion order.
        matched.sort_by(|(idx_a, a), (idx_b, b)| {
            b.path
                .len()
                .cmp(&a.path.len())
                .then_with(|| b.domain.len().cmp(&a.domain.len()))
                .then_with(|| idx_a.cmp(idx_b))
        });

        let header = matched
            .into_iter()
            .map(|(_, c)| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; ");

        Some(header)
    }

    /// Extracts any Baitian / Aoqi session parameters (such as `sid`, `sessionstr`,
    /// `btst_f_sessionstr`, `btst_uuid`, `aq_qq_login_sid`, `btst_f_uid`, `btst_token`)
    /// from a callback URL's query string or fragment.
    pub fn parse_cookies_from_callback_url(url_str: &str) -> Vec<LoginSessionCookie> {
        let Ok(parsed) = Url::parse(url_str) else {
            return Vec::new();
        };
        let Some(host) = parsed.host_str() else {
            return Vec::new();
        };
        let domain = default_cookie_domain_for_host(host);

        let mut pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();

        if let Some(fragment) = parsed.fragment() {
            let frag_query = fragment.strip_prefix('?').unwrap_or(fragment);
            if frag_query.contains('=') {
                for (k, v) in form_urlencoded::parse(frag_query.as_bytes()) {
                    pairs.push((k.into_owned(), v.into_owned()));
                }
            }
        }

        // Track `(cookie, is_canonical)` so explicit canonical names win over short aliases.
        let mut extracted: Vec<(LoginSessionCookie, bool)> = Vec::new();
        for (raw_key, raw_val) in pairs {
            let value = raw_val.trim();
            if value.is_empty() {
                continue;
            }
            let Some((cookie_name, is_canonical)) = map_callback_param(&raw_key) else {
                continue;
            };
            if let Some((existing, existing_canonical)) = extracted
                .iter_mut()
                .find(|(c, _)| c.name == cookie_name)
            {
                if is_canonical || !*existing_canonical {
                    existing.value = value.to_owned();
                    *existing_canonical = is_canonical;
                }
            } else {
                extracted.push((
                    LoginSessionCookie {
                        name: cookie_name.to_owned(),
                        value: value.to_owned(),
                        domain: domain.clone(),
                        path: "/".to_owned(),
                    },
                    is_canonical,
                ));
            }
        }

        extracted.into_iter().map(|(c, _)| c).collect()
    }
}

/// Checks whether a cookie domain belongs to Baitian / Aoqi Legend domains.
pub(crate) fn is_aoqi_cookie_domain(domain: &str) -> bool {
    let bare = domain.trim().trim_start_matches('.').to_ascii_lowercase();
    bare == "100bt.com"
        || bare.ends_with(".100bt.com")
        || bare == "9aoqi.com"
        || bare.ends_with(".9aoqi.com")
}

/// Maps callback query parameter names to canonical Aoqi/Baitian cookie names.
/// Returns `(canonical_cookie_name, is_canonical)`.
fn map_callback_param(raw_key: &str) -> Option<(&'static str, bool)> {
    match raw_key.trim().to_ascii_lowercase().as_str() {
        "btst_f_sessionstr" => Some(("btst_f_sessionstr", true)),
        "sessionstr" => Some(("btst_f_sessionstr", false)),
        "btst_uuid" => Some(("btst_uuid", true)),
        "aq_qq_login_sid" => Some(("aq_qq_login_sid", true)),
        "sid" => Some(("aq_qq_login_sid", false)),
        "btst_f_uid" => Some(("btst_f_uid", true)),
        "btst_token" => Some(("btst_token", true)),
        _ => None,
    }
}

fn default_cookie_domain_for_host(host: &str) -> String {
    let lower = host.trim().to_ascii_lowercase();
    if lower == "100bt.com" || lower.ends_with(".100bt.com") {
        ".100bt.com".to_owned()
    } else if lower == "9aoqi.com" || lower.ends_with(".9aoqi.com") {
        ".9aoqi.com".to_owned()
    } else {
        lower
    }
}

/// RFC 6265 domain matching:
/// - Leading `.` (e.g. `.100bt.com`) matches the bare domain and all subdomains.
/// - No leading `.` (e.g. `aoqi.100bt.com`) matches the exact host only.
fn domain_matches(cookie_domain: &str, request_host: &str) -> bool {
    let cookie_domain = cookie_domain.trim().to_ascii_lowercase();
    if cookie_domain.is_empty() || request_host.is_empty() {
        return false;
    }

    if let Some(bare) = cookie_domain.strip_prefix('.') {
        if bare.is_empty() {
            return false;
        }
        if request_host == bare {
            return true;
        }
        if request_host.len() > bare.len() && request_host.ends_with(bare) {
            let dot_idx = request_host.len() - bare.len() - 1;
            return request_host.as_bytes()[dot_idx] == b'.';
        }
        false
    } else {
        request_host == cookie_domain
    }
}

/// RFC 6265 §5.1.4 path matching.
fn path_matches(cookie_path: &str, request_path: &str) -> bool {
    let cookie_path = if cookie_path.is_empty() {
        "/"
    } else {
        cookie_path
    };
    let request_path = if request_path.is_empty() {
        "/"
    } else {
        request_path
    };

    if request_path == cookie_path {
        return true;
    }
    if !request_path.starts_with(cookie_path) {
        return false;
    }
    cookie_path.ends_with('/') || request_path.as_bytes().get(cookie_path.len()) == Some(&b'/')
}
