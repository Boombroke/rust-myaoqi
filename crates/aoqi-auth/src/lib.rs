//! Embedded official login and Windows DPAPI-encrypted account sessions.
//!
//! # Guarantees
//! - Plaintext session cookies are **never** written to disk.
//! - Cookie values are **never** printed in `Debug`, `Display`, or errors.
//! - The game client uses an InPrivate child WebView2 with a per-login profile.
//!   The older browser session API is retained for compatibility only.

mod browser;
mod cdp_lite;
mod cookie_jar;
mod ephemeral;
mod embedded;
pub use embedded::EmbeddedLoginSession;
/// Account manager entry used before the SWF has supplied its login URL.
pub const EMBEDDED_LOGIN_URL: &str = "https://account.100bt.com/game/auth/login.html?gameName=aoqi&action=login";
mod error;

pub use browser::detect_system_browser;
pub use cookie_jar::{account_session_path, session_file_path, CookieJarStore, SESSION_FILE_NAME};
pub use ephemeral::{EphemeralLoginSession, LoginState, DEFAULT_LOGIN_URL};
pub use error::AuthError;

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::{Duration, Instant};

    use aoqi_config::RuntimePaths;
    use aoqi_protocol::LoginSessionCookie;

    use super::*;
    use crate::cdp_lite::websocket_accept;
    use crate::ephemeral::new_test_child_process;

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    fn make_test_dir(tag: &str) -> PathBuf {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "aoqi-auth-test-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create test temp dir");
        dir
    }

    // -----------------------------------------------------------------------
    // 1. DPAPI encrypted persistence & plaintext secrecy verification
    // -----------------------------------------------------------------------

    #[cfg(windows)]
    #[test]
    fn dpapi_save_and_load_roundtrip_hides_plaintext_on_disk() {
        let dir = make_test_dir("dpapi-roundtrip");
        let session_path = session_file_path(&dir);

        let mut jar = CookieJarStore::new();
        let secret_session = "SUPER_SECRET_BTST_SESSION_TOKEN_987654321";
        let secret_qq = "TOP_SECRET_QQ_SID_AABBCCDD";
        jar.set_cookie_kv("btst_f_sessionstr", secret_session, ".100bt.com");
        jar.set_cookie(LoginSessionCookie {
            name: "aq_qq_login_sid".to_owned(),
            value: secret_qq.to_owned(),
            domain: "aoqi.100bt.com".to_owned(),
            path: "/play".to_owned(),
        });

        jar.save_encrypted(&session_path)
            .expect("save_encrypted should succeed");
        assert!(session_path.is_file(), "session.dpapi must exist");

        // Verify raw file on disk contains NO plaintext secret bytes or cookie names.
        let raw_bytes = fs::read(&session_path).expect("read raw .dpapi file");
        assert!(!raw_bytes.is_empty());
        assert!(
            !raw_bytes
                .windows(secret_session.len())
                .any(|w| w == secret_session.as_bytes()),
            "raw .dpapi file must never contain plaintext session token"
        );
        assert!(
            !raw_bytes
                .windows(secret_qq.len())
                .any(|w| w == secret_qq.as_bytes()),
            "raw .dpapi file must never contain plaintext QQ sid"
        );
        assert!(
            !raw_bytes
                .windows(b"btst_f_sessionstr".len())
                .any(|w| w == b"btst_f_sessionstr"),
            "raw .dpapi file must not expose plaintext cookie JSON"
        );

        let loaded =
            CookieJarStore::load_encrypted(&session_path).expect("load_encrypted should succeed");
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.get_cookie("btst_f_sessionstr"), Some(secret_session));
        assert_eq!(loaded.get_cookie("aq_qq_login_sid"), Some(secret_qq));
        assert!(loaded.has_baitian_session());

        // Atomic overwrite works cleanly when saving again.
        let mut updated = loaded;
        updated.set_cookie_kv("btst_f_sessionstr", "ROTATED_SECRET_TOKEN_2", ".100bt.com");
        updated
            .save_encrypted(&session_path)
            .expect("atomic overwrite should succeed");

        let reloaded = CookieJarStore::load_encrypted(&session_path).expect("reload updated");
        assert_eq!(
            reloaded.get_cookie("btst_f_sessionstr"),
            Some("ROTATED_SECRET_TOKEN_2")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_encrypted_missing_file_returns_empty_jar() {
        let dir = make_test_dir("missing-file");
        let missing = dir.join("nonexistent").join(SESSION_FILE_NAME);
        let jar = CookieJarStore::load_encrypted(&missing)
            .expect("missing session file should return empty jar");
        assert!(jar.is_empty());
        assert!(!jar.has_baitian_session());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn load_encrypted_corrupted_ciphertext_returns_crypto_error() {
        let dir = make_test_dir("corrupted");
        let session_path = session_file_path(&dir);
        fs::write(&session_path, b"not-valid-dpapi-ciphertext").expect("write bogus file");

        let err = CookieJarStore::load_encrypted(&session_path)
            .expect_err("corrupted ciphertext must fail");
        assert!(matches!(err, AuthError::Crypto(_)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn clear_and_delete_wipes_memory_and_removes_file() {
        let dir = make_test_dir("clear-delete");
        let session_path = session_file_path(&dir);

        let mut jar = CookieJarStore::new();
        jar.set_cookie_kv("btst_uuid", "secret-uuid-val", ".100bt.com");
        jar.save_encrypted(&session_path).expect("save_encrypted");
        assert!(session_path.exists());

        jar.clear_and_delete(&session_path)
            .expect("clear_and_delete should succeed");
        assert!(jar.is_empty());
        assert!(!jar.has_baitian_session());
        assert!(!session_path.exists());

        // Calling clear_and_delete again on already-deleted file is idempotent.
        jar.clear_and_delete(&session_path)
            .expect("clear_and_delete on missing file is Ok");

        let _ = fs::remove_dir_all(&dir);
    }

    // -----------------------------------------------------------------------
    // 2. Privacy: Debug formatting must NEVER leak cookie values
    // -----------------------------------------------------------------------

    #[test]
    fn debug_output_redacts_cookie_values() {
        let mut jar = CookieJarStore::new();
        let secret = "ULTRA_SECRET_DO_NOT_LOG_12345";
        jar.set_cookie_kv("btst_f_sessionstr", secret, ".100bt.com");

        let debug_text = format!("{jar:?}");
        assert!(
            !debug_text.contains(secret),
            "Debug output leaked secret cookie value: {debug_text}"
        );
        assert!(debug_text.contains("btst_f_sessionstr"));
        assert!(debug_text.contains("<redacted>"));
    }

    // -----------------------------------------------------------------------
    // 3. Upsert, delete, and Baitian session detection
    // -----------------------------------------------------------------------

    #[test]
    fn upsert_and_delete_cookies_by_name_domain_path() {
        let mut jar = CookieJarStore::new();
        jar.set_cookie(LoginSessionCookie {
            name: "sid".to_owned(),
            value: "v1".to_owned(),
            domain: ".100BT.COM".to_owned(),
            path: "/".to_owned(),
        });
        jar.set_cookie(LoginSessionCookie {
            name: "sid".to_owned(),
            value: "v2".to_owned(),
            domain: ".100bt.com".to_owned(),
            path: "/".to_owned(),
        });
        assert_eq!(jar.len(), 1, "same name+domain+path must upsert in place");
        assert_eq!(jar.get_cookie("sid"), Some("v2"));

        // Different path creates a distinct entry.
        jar.set_cookie(LoginSessionCookie {
            name: "sid".to_owned(),
            value: "v_play".to_owned(),
            domain: ".100bt.com".to_owned(),
            path: "/play".to_owned(),
        });
        assert_eq!(jar.len(), 2);

        // Blank cookie name is ignored.
        jar.set_cookie_kv("   ", "ignored", ".100bt.com");
        assert_eq!(jar.len(), 2);

        jar.delete_cookie("sid");
        assert!(jar.is_empty());
        assert_eq!(jar.get_cookie("sid"), None);
    }

    #[test]
    fn has_baitian_session_checks_known_non_empty_cookies() {
        let mut jar = CookieJarStore::new();
        assert!(!jar.has_baitian_session());

        jar.set_cookie_kv("unrelated", "123", ".100bt.com");
        assert!(!jar.has_baitian_session());

        jar.set_cookie_kv("btst_f_sessionstr", "   ", ".100bt.com");
        assert!(!jar.has_baitian_session());

        jar.set_cookie_kv("btst_f_sessionstr", "real_session", ".100bt.com");
        assert!(jar.has_baitian_session());

        jar.delete_cookie("btst_f_sessionstr");
        assert!(!jar.has_baitian_session());

        jar.set_cookie_kv("btst_uuid", "uuid_1", ".100bt.com");
        assert!(jar.has_baitian_session());

        jar.delete_cookie("btst_uuid");
        jar.set_cookie_kv("aq_qq_login_sid", "qq_sid_1", ".100bt.com");
        assert!(jar.has_baitian_session());
    }

    // -----------------------------------------------------------------------
    // 4. Domain and path matching (`cookie_header_for_url`)
    // -----------------------------------------------------------------------

    #[test]
    fn cookie_header_for_url_domain_and_path_matching() {
        let mut jar = CookieJarStore::new();
        jar.set_cookie_kv("btst_f_sessionstr", "sess1", ".100bt.com");
        jar.set_cookie(LoginSessionCookie {
            name: "play_only".to_owned(),
            value: "p1".to_owned(),
            domain: "aoqi.100bt.com".to_owned(),
            path: "/play".to_owned(),
        });
        jar.set_cookie_kv("acct_only", "a1", "account.100bt.com");
        jar.set_cookie_kv("other_site", "o1", ".9aoqi.com");

        // Subdomain + matching /play/ path -> more specific path comes first.
        let play_hdr = jar
            .cookie_header_for_url("https://aoqi.100bt.com/play/start.swf")
            .expect("should match aoqi play");
        assert_eq!(play_hdr, "play_only=p1; btst_f_sessionstr=sess1");

        // /playground must NOT match path /play (RFC 6265 boundary check).
        let playground_hdr = jar
            .cookie_header_for_url("https://aoqi.100bt.com/playground/index.html")
            .expect("should match .100bt.com only");
        assert_eq!(playground_hdr, "btst_f_sessionstr=sess1");

        // account.100bt.com gets acct_only + .100bt.com, NOT aoqi.100bt.com.
        let acct_hdr = jar
            .cookie_header_for_url("https://account.100bt.com/login")
            .expect("should match account");
        assert_eq!(acct_hdr, "acct_only=a1; btst_f_sessionstr=sess1");

        // Bare apex 100bt.com matches .100bt.com.
        let apex_hdr = jar
            .cookie_header_for_url("https://100bt.com/")
            .expect("apex domain matches .100bt.com");
        assert_eq!(apex_hdr, "btst_f_sessionstr=sess1");

        // Lookalike suffix evil100bt.com must NOT match .100bt.com.
        assert_eq!(
            jar.cookie_header_for_url("https://evil100bt.com/play/"),
            None
        );

        // Invalid URL returns None.
        assert_eq!(jar.cookie_header_for_url("not a valid url"), None);
    }

    // -----------------------------------------------------------------------
    // 5. Callback URL cookie parsing
    // -----------------------------------------------------------------------

    #[test]
    fn parse_cookies_from_callback_url_extracts_query_and_fragment_params() {
        let url = "https://aoqi.100bt.com/play/?sid=qq_alias_1&sessionstr=sess_abc&btst_uuid=u42&ignored=foo";
        let cookies = CookieJarStore::parse_cookies_from_callback_url(url);
        let mut jar = CookieJarStore::new();
        jar.merge_cookies(cookies);

        assert_eq!(jar.len(), 3);
        assert_eq!(jar.get_cookie("btst_f_sessionstr"), Some("sess_abc"));
        assert_eq!(jar.get_cookie("aq_qq_login_sid"), Some("qq_alias_1"));
        assert_eq!(jar.get_cookie("btst_uuid"), Some("u42"));
        assert_eq!(jar.get_cookie("ignored"), None);
        assert!(jar.has_baitian_session());
        assert_eq!(jar.all_cookies()[0].domain, ".100bt.com");

        // Explicit canonical key overrides alias key in the same URL.
        let url_override = "https://aoqi.100bt.com/play/?sid=old_alias&aq_qq_login_sid=canonical_sid#btst_f_sessionstr=frag_sess";
        let mut jar2 = CookieJarStore::new();
        jar2.merge_cookies(CookieJarStore::parse_cookies_from_callback_url(url_override));
        assert_eq!(jar2.get_cookie("aq_qq_login_sid"), Some("canonical_sid"));
        assert_eq!(jar2.get_cookie("btst_f_sessionstr"), Some("frag_sess"));

        // Invalid URL yields empty vec cleanly.
        assert!(CookieJarStore::parse_cookies_from_callback_url(":::bad").is_empty());
    }

    // -----------------------------------------------------------------------
    // 6. Browser detection & RuntimePaths integration
    // -----------------------------------------------------------------------

    #[test]
    fn detect_system_browser_prefers_valid_override_and_handles_missing() {
        let dir = make_test_dir("browser-detect");
        let fake_browser = dir.join("custom-edge.exe");
        fs::write(&fake_browser, b"MZ").expect("write dummy exe");

        let found = detect_system_browser(Some(fake_browser.to_str().unwrap()));
        assert_eq!(found, Some(fake_browser.clone()));

        // Non-existent preferred path falls through gracefully without panicking.
        let missing = dir.join("does-not-exist.exe");
        let fallback = detect_system_browser(Some(missing.to_str().unwrap()));
        if let Some(ref p) = fallback {
            assert!(p.is_file(), "fallback browser path must exist on disk");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn account_session_path_uses_runtime_paths_sanitized_profile_dir() {
        let paths = RuntimePaths::from_root(r"C:\AoqiRoot");
        let session = account_session_path(&paths, "player/01!");
        assert_eq!(
            session,
            PathBuf::from(r"C:\AoqiRoot\data\profiles\player_01\session.dpapi")
        );
    }

    // -----------------------------------------------------------------------
    // 7. LoginState lifecycle & URL validation
    // -----------------------------------------------------------------------

    #[test]
    fn login_state_terminal_flags_and_start_url_validation() {
        assert_eq!(LoginState::default(), LoginState::Idle);
        assert!(!LoginState::Idle.is_terminal());
        assert!(!LoginState::Launching.is_terminal());
        assert!(!LoginState::WaitingUserLogin {
            url: DEFAULT_LOGIN_URL.to_owned(),
            browser: "Microsoft Edge".to_owned(),
        }
        .is_terminal());
        assert!(LoginState::Succeeded { cookie_count: 3 }.is_terminal());
        assert!(LoginState::Cancelled.is_terminal());
        assert!(LoginState::Failed("err".to_owned()).is_terminal());

        let dir = make_test_dir("invalid-url");
        assert!(matches!(
            EphemeralLoginSession::start("", None, &dir),
            Err(AuthError::InvalidUrl(_))
        ));
        assert!(matches!(
            EphemeralLoginSession::start("file:///C:/Windows/calc.exe", None, &dir),
            Err(AuthError::InvalidUrl(_))
        ));
        assert!(matches!(
            EphemeralLoginSession::start("javascript:alert(1)", None, &dir),
            Err(AuthError::InvalidUrl(_))
        ));
        let _ = fs::remove_dir_all(&dir);
    }

    // -----------------------------------------------------------------------
    // 8. End-to-end mock loopback CDP server tests (capture, fallback, cancel, drop)
    // -----------------------------------------------------------------------

    struct MockCdpServer {
        port: u16,
        stop: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl Drop for MockCdpServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn spawn_mock_cdp_server(
        page_url: String,
        cookies_json: String,
        fail_network_method: bool,
    ) -> MockCdpServer {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock CDP");
        let port = listener.local_addr().unwrap().port();
        listener
            .set_nonblocking(true)
            .expect("set_nonblocking mock listener");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_clone.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                        handle_mock_cdp_conn(
                            stream,
                            port,
                            &page_url,
                            &cookies_json,
                            fail_network_method,
                        );
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        MockCdpServer {
            port,
            stop,
            handle: Some(handle),
        }
    }

    fn handle_mock_cdp_conn(
        stream: std::net::TcpStream,
        port: u16,
        page_url: &str,
        cookies_json: &str,
        fail_network_method: bool,
    ) {
        let mut reader = BufReader::new(stream);
        let mut req_line = String::new();
        if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
            return;
        }
        let mut ws_key = None;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case("sec-websocket-key") {
                    ws_key = Some(v.trim().to_owned());
                }
            }
        }

        if req_line.starts_with("GET /json/list ") {
            let body = format!(
                r#"[{{"id":"p1","type":"page","url":"{page_url}","webSocketDebuggerUrl":"ws://127.0.0.1:{port}/devtools/page/p1"}}]"#
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = reader.get_mut().write_all(resp.as_bytes());
            let _ = reader.get_mut().flush();
            return;
        }

        if req_line.starts_with("GET /devtools/page/p1 ") {
            let Some(key) = ws_key else {
                return;
            };
            let accept = websocket_accept(&key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            if reader.get_mut().write_all(resp.as_bytes()).is_err() {
                return;
            }
            let _ = reader.get_mut().flush();

            // Handle up to 2 RPC calls (e.g. Network.getAllCookies -> Storage.getCookies fallback).
            for _ in 0..3 {
                let Some(msg) = read_masked_client_ws_frame(&mut reader) else {
                    break;
                };
                let Ok(val) = serde_json::from_str::<serde_json::Value>(&msg) else {
                    break;
                };
                let id = val.get("id").and_then(|v| v.as_u64()).unwrap_or(1);
                let method = val.get("method").and_then(|v| v.as_str()).unwrap_or("");

                // Send an unsolicited CDP event first to verify the client ignores it.
                let event = r#"{"method":"Network.loadingFinished","params":{}}"#;
                let _ = write_server_ws_text_frame(reader.get_mut(), event.as_bytes());

                let reply = if fail_network_method && method == "Network.getAllCookies" {
                    format!(
                        r#"{{"id":{id},"error":{{"code":-32601,"message":"Method not found"}}}}"#
                    )
                } else {
                    format!(r#"{{"id":{id},"result":{{"cookies":{cookies_json}}}}}"#)
                };
                if write_server_ws_text_frame(reader.get_mut(), reply.as_bytes()).is_err() {
                    break;
                }
            }
        }
    }

    fn read_masked_client_ws_frame<R: Read>(reader: &mut R) -> Option<String> {
        let mut hdr = [0u8; 2];
        reader.read_exact(&mut hdr).ok()?;
        let opcode = hdr[0] & 0x0f;
        if opcode == 0x8 {
            return None;
        }
        let masked = hdr[1] & 0x80 != 0;
        let len7 = hdr[1] & 0x7f;
        let len = match len7 {
            0..=125 => len7 as usize,
            126 => {
                let mut b = [0u8; 2];
                reader.read_exact(&mut b).ok()?;
                u16::from_be_bytes(b) as usize
            }
            _ => return None,
        };
        let mask = if masked {
            let mut m = [0u8; 4];
            reader.read_exact(&mut m).ok()?;
            Some(m)
        } else {
            None
        };
        let mut payload = vec![0u8; len];
        reader.read_exact(&mut payload).ok()?;
        if let Some(m) = mask {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= m[i & 3];
            }
        }
        String::from_utf8(payload).ok()
    }

    fn write_server_ws_text_frame<W: Write>(writer: &mut W, payload: &[u8]) -> std::io::Result<()> {
        let mut frame = Vec::with_capacity(payload.len() + 4);
        frame.push(0x81);
        if payload.len() <= 125 {
            frame.push(payload.len() as u8);
        } else {
            frame.push(126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(payload);
        writer.write_all(&frame)?;
        writer.flush()
    }

    #[cfg(windows)]
    fn spawn_dummy_sleeper() -> std::process::Child {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("cmd.exe")
            .args(["/C", "ping -n 30 127.0.0.1 >nul"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn dummy process")
    }

    #[cfg(windows)]
    fn assert_process_dead(pid: u32) {
        if let Ok(raw) = aoqi_win32::open_process_by_pid(pid) {
            let status = aoqi_win32::handle_try_wait(raw);
            aoqi_win32::close_raw_handle(raw);
            assert!(
                matches!(status, Ok(Some(_))),
                "process {pid} should have exited after termination, got {status:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn ephemeral_session_captures_aoqi_cookies_kills_tree_and_deletes_profile() {
        let cookies_json = r#"[
            {"name":"btst_f_sessionstr","value":"CAPTURED_SESSION_999","domain":".100bt.com","path":"/"},
            {"name":"aoqi_extra","value":"ext_val","domain":".9aoqi.com","path":"/"},
            {"name":"third_party","value":"should_not_capture","domain":".example.com","path":"/"}
        ]"#;
        let server = spawn_mock_cdp_server(
            "https://account.100bt.com/login".to_owned(),
            cookies_json.to_owned(),
            false,
        );

        let profile_dir = make_test_dir("ephemeral-capture");
        fs::write(profile_dir.join("Preferences"), b"{}").expect("seed profile dir");
        let dummy = spawn_dummy_sleeper();
        let pid = dummy.id();

        let session = EphemeralLoginSession::start_with_parts(
            "https://account.100bt.com/login".to_owned(),
            "Mock Edge".to_owned(),
            server.port,
            profile_dir.clone(),
            new_test_child_process(dummy),
            Duration::from_millis(50),
            Duration::from_secs(10),
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.state().is_terminal() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(25));
        }

        assert_eq!(session.state(), LoginState::Succeeded { cookie_count: 2 });
        assert!(
            !profile_dir.exists(),
            "ephemeral profile dir must be deleted immediately on capture"
        );
        assert_process_dead(pid);

        // Debug output must never leak captured cookie values.
        let dbg = format!("{session:?}");
        assert!(!dbg.contains("CAPTURED_SESSION_999"));

        let captured = session
            .take_captured_cookies()
            .expect("captured cookies must be present");
        assert_eq!(captured.len(), 2);
        assert!(session.take_captured_cookies().is_none());

        let mut jar = CookieJarStore::new();
        jar.merge_cookies(captured);
        assert_eq!(
            jar.get_cookie("btst_f_sessionstr"),
            Some("CAPTURED_SESSION_999")
        );
        assert_eq!(jar.get_cookie("aoqi_extra"), Some("ext_val"));
        assert_eq!(jar.get_cookie("third_party"), None);
    }

    #[cfg(windows)]
    #[test]
    fn ephemeral_session_falls_back_to_storage_get_cookies_and_play_redirect() {
        // Test both Storage.getCookies fallback AND redirect back to aoqi.100bt.com/play/ with cookies.
        let cookies_json = r#"[
            {"name":"btst_uuid","value":"UUID_FROM_STORAGE","domain":".100bt.com","path":"/"}
        ]"#;
        let server = spawn_mock_cdp_server(
            "https://aoqi.100bt.com/play/".to_owned(),
            cookies_json.to_owned(),
            true, // Force Network.getAllCookies error to exercise Storage.getCookies fallback
        );

        let profile_dir = make_test_dir("ephemeral-fallback");
        let dummy = spawn_dummy_sleeper();

        let session = EphemeralLoginSession::start_with_parts(
            "https://account.100bt.com/login".to_owned(),
            "Mock Edge".to_owned(),
            server.port,
            profile_dir.clone(),
            new_test_child_process(dummy),
            Duration::from_millis(50),
            Duration::from_secs(10),
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.state().is_terminal() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(25));
        }

        assert_eq!(session.state(), LoginState::Succeeded { cookie_count: 1 });
        assert!(!profile_dir.exists());

        let captured = session.take_captured_cookies().expect("captured cookies");
        assert_eq!(captured[0].name, "btst_uuid");
        assert_eq!(captured[0].value, "UUID_FROM_STORAGE");
    }

    #[cfg(windows)]
    #[test]
    fn ephemeral_session_cancel_and_drop_cleanup_process_and_profile() {
        let server = spawn_mock_cdp_server(
            "https://account.100bt.com/login".to_owned(),
            "[]".to_owned(),
            false,
        );

        // Test explicit cancel().
        let profile_cancel = make_test_dir("ephemeral-cancel");
        let dummy_cancel = spawn_dummy_sleeper();
        let pid_cancel = dummy_cancel.id();
        let mut session = EphemeralLoginSession::start_with_parts(
            "https://account.100bt.com/login".to_owned(),
            "Mock Edge".to_owned(),
            server.port,
            profile_cancel.clone(),
            new_test_child_process(dummy_cancel),
            Duration::from_millis(50),
            Duration::from_secs(30),
        );
        thread::sleep(Duration::from_millis(120));
        assert!(matches!(
            session.state(),
            LoginState::WaitingUserLogin { .. }
        ));
        session.cancel();
        assert_eq!(session.state(), LoginState::Cancelled);
        assert!(
            !profile_cancel.exists(),
            "cancel() must remove ephemeral profile dir"
        );
        assert_process_dead(pid_cancel);
        assert!(session.take_captured_cookies().is_none());

        // Test Drop without calling cancel().
        let profile_drop = make_test_dir("ephemeral-drop");
        let dummy_drop = spawn_dummy_sleeper();
        let pid_drop = dummy_drop.id();
        {
            let _session = EphemeralLoginSession::start_with_parts(
                "https://account.100bt.com/login".to_owned(),
                "Mock Edge".to_owned(),
                server.port,
                profile_drop.clone(),
                new_test_child_process(dummy_drop),
                Duration::from_millis(50),
                Duration::from_secs(30),
            );
            thread::sleep(Duration::from_millis(100));
        }
        assert!(
            !profile_drop.exists(),
            "Drop must remove ephemeral profile dir"
        );
        assert_process_dead(pid_drop);
    }

    #[cfg(windows)]
    #[test]
    fn ephemeral_session_times_out_and_cleans_up_resources() {
        let server = spawn_mock_cdp_server(
            "https://account.100bt.com/login".to_owned(),
            "[]".to_owned(),
            false,
        );

        let profile_dir = make_test_dir("ephemeral-timeout");
        let dummy = spawn_dummy_sleeper();
        let pid = dummy.id();

        let session = EphemeralLoginSession::start_with_parts(
            "https://account.100bt.com/login".to_owned(),
            "Mock Edge".to_owned(),
            server.port,
            profile_dir.clone(),
            new_test_child_process(dummy),
            Duration::from_millis(40),
            Duration::from_millis(150),
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.state().is_terminal() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(25));
        }

        assert!(
            matches!(session.state(), LoginState::Failed(ref msg) if msg.contains("timed out")),
            "expected timeout failure state, got {:?}",
            session.state()
        );
        assert!(!profile_dir.exists());
        assert_process_dead(pid);
    }

    #[test]
    fn baitian_game_auth_sid_url_rewrite_and_h5_redirect_detection() {
        let mut jar = CookieJarStore::new();
        jar.set_cookie_kv("game_auth_sid", "LIVE_SID_PLACEHOLDER", ".100bt.com");
        assert!(jar.has_baitian_session());

        let rewritten = crate::ephemeral::validate_login_url(
            "http://account.100bt.com/game/auth/login.html?gameName=aoqi&action=startgame",
        )
        .expect("should parse and rewrite Baitian startgame URL");
        assert_eq!(rewritten.scheme(), "https");
        assert!(rewritten.as_str().contains("action=login"));
        assert!(!rewritten.as_str().contains("action=startgame"));

        assert!(crate::ephemeral::is_aoqi_play_url(
            "https://aoqi.100bt.com/play/play.html"
        ));
        assert!(crate::ephemeral::is_aoqi_play_url(
            "https://aoqi.100bt.com/h5/"
        ));
        assert!(!crate::ephemeral::is_aoqi_play_url(
            "https://account.100bt.com/game/auth/login.html"
        ));
    }
}
