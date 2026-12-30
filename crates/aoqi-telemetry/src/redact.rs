const REDACTED: &str = "<redacted>";

/// Keys whose `key=value` or `key: "value"` forms are always scrubbed.
const KV_SENSITIVE_KEYS: &[&[u8]] = &[
    b"btst_f_sessionstr",
    b"btst_uuid",
    b"aq_qq_login_sid",
    b"game_auth_sid",
    b"his_auth_sid",
    b"his_nickname_auth_sid_aoqi",
    b"game_auth_web_login_sid",
    b"cookie",
    b"token",
    b"password",
    b"passwd",
];

/// Keys whose unquoted `key: "quoted"` (e.g. Rust `Debug` output) forms are scrubbed.
/// (`cookie:` and `authorization:` are handled separately as HTTP headers too.)
const DEBUG_COLON_KEYS: &[&[u8]] = &[
    b"btst_f_sessionstr",
    b"btst_uuid",
    b"aq_qq_login_sid",
    b"game_auth_sid",
    b"his_auth_sid",
    b"his_nickname_auth_sid_aoqi",
    b"game_auth_web_login_sid",
    b"token",
    b"password",
    b"passwd",
];

/// HTTP `Authorization:` schemes followed by a single non-whitespace credential token.
const SINGLE_TOKEN_AUTH_SCHEMES: &[&[u8]] = &[
    b"bearer",
    b"basic",
    b"token",
    b"apikey",
    b"oauth",
    b"jwt",
    b"negotiate",
    b"ntlm",
];

/// HTTP `Authorization:` schemes whose credentials may contain spaces/commas until EOL.
const MULTI_WORD_AUTH_SCHEMES: &[&[u8]] = &[
    b"digest",
    b"aws4-hmac-sha256",
    b"hoba",
    b"mutual",
    b"scram-sha-256",
];

/// Scrubs sensitive credentials, session cookies, auth headers, and tokens from
/// arbitrary log or UI text, replacing secret values with `<redacted>` while
/// keeping surrounding structure readable.
///
/// Covered patterns (case-insensitive):
/// - `btst_f_sessionstr=...`, `btst_uuid=...`, `aq_qq_login_sid=...`
/// - `--cookie <val>`, `--cookie=<val>`, `cookie=<val>`, `Cookie: <val>`
/// - `token=<val>`, `"token":"..."`, `Authorization: ...`, `password=...`
/// - Quoted JSON/dict and Rust `Debug` forms for the above keys.
pub fn redact_sensitive(input: &str) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    let mut last_copied = 0;

    while i < len {
        let b = bytes[i];
        // Non-ASCII bytes cannot start any sensitive ASCII keyword or delimiter;
        // skip the entire UTF-8 sequence to stay strictly on char boundaries.
        if b >= 0x80 {
            let ch_len = input[i..].chars().next().map_or(1, char::len_utf8);
            i += ch_len;
            continue;
        }

        // 1. CLI flag `--cookie <val>` or `--cookie=<val>`
        if b == b'-' {
            if let Some((prefix_end, val_start, val_end, close_end)) = try_match_cli_cookie(bytes, i) {
                out.push_str(&input[last_copied..prefix_end]);
                if val_end > val_start {
                    out.push_str(REDACTED);
                }
                out.push_str(&input[val_end..close_end]);
                i = close_end;
                last_copied = close_end;
                continue;
            }
        }

        // 2. Quoted JSON/dict key: `"token":"..."`, `'password': '...'`, `\"token\":\"...\"`
        if b == b'"' || b == b'\'' || (b == b'\\' && bytes.get(i + 1) == Some(&b'"')) {
            if let Some((prefix_end, val_start, val_end, close_end)) = try_match_quoted_kv(bytes, i) {
                out.push_str(&input[last_copied..prefix_end]);
                if val_end > val_start {
                    out.push_str(REDACTED);
                }
                out.push_str(&input[val_end..close_end]);
                i = close_end;
                last_copied = close_end;
                continue;
            }
        }

        // 3. HTTP headers `Authorization: ...` and `Cookie: ...` (including `Set-Cookie:`)
        if (b == b'a' || b == b'A') && is_word_boundary_before(bytes, i) {
            if let Some((prefix_end, val_start, val_end, close_end)) =
                try_match_authorization_header(bytes, i)
            {
                out.push_str(&input[last_copied..prefix_end]);
                if val_end > val_start {
                    out.push_str(REDACTED);
                }
                out.push_str(&input[val_end..close_end]);
                i = close_end;
                last_copied = close_end;
                continue;
            }
        }

        if (b == b'c' || b == b'C') && is_word_boundary_before(bytes, i) {
            if let Some((prefix_end, val_start, val_end, close_end)) =
                try_match_cookie_header(bytes, i)
            {
                out.push_str(&input[last_copied..prefix_end]);
                if val_end > val_start {
                    out.push_str(REDACTED);
                }
                out.push_str(&input[val_end..close_end]);
                i = close_end;
                last_copied = close_end;
                continue;
            }
        }

        // 4. Unquoted `key: "quoted"` (e.g. Rust `Debug` format `Hello { token: "..." }`)
        if is_word_boundary_before(bytes, i) {
            if let Some((prefix_end, val_start, val_end, close_end)) =
                try_match_debug_colon_kv(bytes, i)
            {
                out.push_str(&input[last_copied..prefix_end]);
                if val_end > val_start {
                    out.push_str(REDACTED);
                }
                out.push_str(&input[val_end..close_end]);
                i = close_end;
                last_copied = close_end;
                continue;
            }
        }

        // 5. `key=value` patterns (`btst_f_sessionstr=`, `btst_uuid=`, `aq_qq_login_sid=`,
        //    `cookie=`, `token=`, `password=`, `passwd=`)
        if is_word_boundary_before(bytes, i) {
            if let Some((prefix_end, val_start, val_end, close_end)) =
                try_match_equals_kv(bytes, i)
            {
                out.push_str(&input[last_copied..prefix_end]);
                if val_end > val_start {
                    out.push_str(REDACTED);
                }
                out.push_str(&input[val_end..close_end]);
                i = close_end;
                last_copied = close_end;
                continue;
            }
        }

        i += 1;
    }

    if last_copied == 0 {
        return input.to_owned();
    }
    out.push_str(&input[last_copied..]);
    out
}

fn is_hws(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

fn is_word_boundary_before(bytes: &[u8], i: usize) -> bool {
    i == 0 || !bytes[i - 1].is_ascii_alphanumeric()
}

fn is_cli_flag_boundary_before(bytes: &[u8], i: usize) -> bool {
    i == 0
        || bytes[i - 1].is_ascii_whitespace()
        || matches!(bytes[i - 1], b'(' | b'[' | b'{' | b'"' | b'\'' | b',' | b';')
}

fn starts_with_ci(bytes: &[u8], pos: usize, needle: &[u8]) -> bool {
    bytes
        .get(pos..pos + needle.len())
        .is_some_and(|slice| slice.eq_ignore_ascii_case(needle))
}

fn skip_hws(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() && is_hws(bytes[pos]) {
        pos += 1;
    }
    pos
}

/// Scans a quoted string starting at `pos` (`"`, `'`, or `\"`).
/// Returns `Some((content_start, content_end, after_close_quote))`.
fn scan_quoted(bytes: &[u8], pos: usize) -> Option<(usize, usize, usize)> {
    if pos >= bytes.len() {
        return None;
    }
    if bytes[pos] == b'\\' && bytes.get(pos + 1) == Some(&b'"') {
        let content_start = pos + 2;
        let mut p = content_start;
        while p < bytes.len() {
            if bytes[p] == b'\r' || bytes[p] == b'\n' {
                return None;
            }
            if bytes[p] == b'\\' {
                if bytes.get(p + 1) == Some(&b'"') {
                    return Some((content_start, p, p + 2));
                }
                if bytes.get(p + 1) == Some(&b'\\') {
                    p += 2;
                    continue;
                }
            }
            p += 1;
        }
        return None;
    }

    let quote = bytes[pos];
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let content_start = pos + 1;
    let mut p = content_start;
    while p < bytes.len() {
        let c = bytes[p];
        if c == b'\r' || c == b'\n' {
            return None;
        }
        if c == b'\\' && p + 1 < bytes.len() {
            p += 2;
            continue;
        }
        if c == quote {
            return Some((content_start, p, p + 1));
        }
        p += 1;
    }
    None
}

/// Matches `--cookie <val>` or `--cookie=<val>`.
/// Returns `(prefix_end, val_start, val_end, close_end)`.
fn try_match_cli_cookie(bytes: &[u8], i: usize) -> Option<(usize, usize, usize, usize)> {
    const FLAG: &[u8] = b"--cookie";
    if !is_cli_flag_boundary_before(bytes, i) || !starts_with_ci(bytes, i, FLAG) {
        return None;
    }
    let after = i + FLAG.len();
    if after >= bytes.len() {
        return None;
    }

    let val_start = if bytes[after] == b'=' {
        after + 1
    } else if is_hws(bytes[after]) {
        skip_hws(bytes, after)
    } else {
        return None;
    };

    if val_start >= bytes.len() || matches!(bytes[val_start], b'\r' | b'\n') {
        return None;
    }
    // Avoid swallowing the next CLI option if `--cookie` had no argument.
    if bytes[after] != b'=' && bytes[val_start..].starts_with(b"--") {
        return None;
    }

    if let Some((c_start, c_end, close_end)) = try_scan_value_quoted(bytes, val_start) {
        return Some((c_start, c_start, c_end, close_end));
    }

    let val_end = scan_cookie_list(bytes, val_start);
    if val_end == val_start {
        return None;
    }
    Some((val_start, val_start, val_end, val_end))
}

/// Matches quoted JSON/dict keys like `"token":"secret"`, `"password": "pw"`, `\"token\":\"secret\"`.
fn try_match_quoted_kv(bytes: &[u8], i: usize) -> Option<(usize, usize, usize, usize)> {
    let (key_start, key_end, after_key_quote) = scan_quoted(bytes, i)?;
    let key = &bytes[key_start..key_end];
    if key.len() > 64 || !is_sensitive_json_key(key) {
        return None;
    }

    let colon_pos = skip_hws(bytes, after_key_quote);
    if bytes.get(colon_pos) != Some(&b':') {
        return None;
    }

    let val_pos = skip_hws(bytes, colon_pos + 1);
    let (val_start, val_end, close_end) = scan_quoted(bytes, val_pos)?;
    Some((val_start, val_start, val_end, close_end))
}

fn is_sensitive_json_key(key: &[u8]) -> bool {
    const EXACT: &[&[u8]] = &[
        b"token",
        b"password",
        b"passwd",
        b"cookie",
        b"set-cookie",
        b"authorization",
        b"btst_f_sessionstr",
        b"btst_uuid",
        b"aq_qq_login_sid",
        b"sessionstr",
        b"secret",
        b"api_key",
        b"apikey",
    ];
    if EXACT.iter().any(|k| key.eq_ignore_ascii_case(k)) {
        return true;
    }

    const SUFFIXES: &[&[u8]] = &[
        b"_token",
        b"-token",
        b"_password",
        b"-password",
        b"_cookie",
        b"-cookie",
        b"_secret",
        b"-secret",
    ];
    SUFFIXES.iter().any(|suffix| {
        key.len() > suffix.len()
            && key[key.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
    })
}

/// Matches `Authorization: ...` header values.
fn try_match_authorization_header(bytes: &[u8], i: usize) -> Option<(usize, usize, usize, usize)> {
    const HDR: &[u8] = b"authorization:";
    if !starts_with_ci(bytes, i, HDR) {
        return None;
    }
    let val_start = skip_hws(bytes, i + HDR.len());
    if val_start >= bytes.len() || matches!(bytes[val_start], b'\r' | b'\n') {
        return None;
    }

    if let Some((c_start, c_end, close_end)) = try_scan_value_quoted(bytes, val_start) {
        return Some((c_start, c_start, c_end, close_end));
    }

    // Preserve known single-token auth schemes (e.g. `Bearer <redacted>`, `Basic <redacted>`).
    for scheme in SINGLE_TOKEN_AUTH_SCHEMES {
        if starts_with_ci(bytes, val_start, scheme) {
            let after_scheme = val_start + scheme.len();
            if after_scheme < bytes.len() && is_hws(bytes[after_scheme]) {
                let cred_start = skip_hws(bytes, after_scheme);
                if cred_start < bytes.len() && !is_header_token_delimiter(bytes[cred_start]) {
                    let cred_end = scan_header_token(bytes, cred_start);
                    if cred_end > cred_start {
                        return Some((cred_start, cred_start, cred_end, cred_end));
                    }
                }
            }
        }
    }

    // Preserve known multi-word auth schemes (e.g. `Digest <redacted>`).
    for scheme in MULTI_WORD_AUTH_SCHEMES {
        if starts_with_ci(bytes, val_start, scheme) {
            let after_scheme = val_start + scheme.len();
            if after_scheme < bytes.len() && is_hws(bytes[after_scheme]) {
                let cred_start = skip_hws(bytes, after_scheme);
                if cred_start < bytes.len() && !matches!(bytes[cred_start], b'\r' | b'\n') {
                    let cred_end = scan_until_eol_or_brace(bytes, cred_start);
                    if cred_end > cred_start {
                        return Some((cred_start, cred_start, cred_end, cred_end));
                    }
                }
            }
        }
    }

    // Fallback: raw value with no recognized scheme.
    let val_end = scan_header_token(bytes, val_start);
    if val_end == val_start {
        return None;
    }
    Some((val_start, val_start, val_end, val_end))
}

/// Matches `Cookie: ...` (and `Set-Cookie: ...`) header values.
fn try_match_cookie_header(bytes: &[u8], i: usize) -> Option<(usize, usize, usize, usize)> {
    const HDR: &[u8] = b"cookie:";
    if !starts_with_ci(bytes, i, HDR) {
        return None;
    }
    let val_start = skip_hws(bytes, i + HDR.len());
    if val_start >= bytes.len() || matches!(bytes[val_start], b'\r' | b'\n') {
        return None;
    }

    if let Some((c_start, c_end, close_end)) = try_scan_value_quoted(bytes, val_start) {
        return Some((c_start, c_start, c_end, close_end));
    }

    let val_end = scan_cookie_list(bytes, val_start);
    if val_end == val_start {
        return None;
    }
    Some((val_start, val_start, val_end, val_end))
}

/// Matches unquoted `key: "quoted"` forms such as Rust `Debug` output.
fn try_match_debug_colon_kv(bytes: &[u8], i: usize) -> Option<(usize, usize, usize, usize)> {
    for key in DEBUG_COLON_KEYS {
        if starts_with_ci(bytes, i, key) && bytes.get(i + key.len()) == Some(&b':') {
            let val_pos = skip_hws(bytes, i + key.len() + 1);
            let (c_start, c_end, close_end) = try_scan_value_quoted(bytes, val_pos)?;
            return Some((c_start, c_start, c_end, close_end));
        }
    }
    None
}

/// Matches `key=value` patterns.
fn try_match_equals_kv(bytes: &[u8], i: usize) -> Option<(usize, usize, usize, usize)> {
    for key in KV_SENSITIVE_KEYS {
        if starts_with_ci(bytes, i, key) && bytes.get(i + key.len()) == Some(&b'=') {
            let val_start = i + key.len() + 1;
            if val_start >= bytes.len() {
                return None;
            }
            if let Some((c_start, c_end, close_end)) = try_scan_value_quoted(bytes, val_start) {
                return Some((c_start, c_start, c_end, close_end));
            }
            let allow_hash = *key == b"password" || *key == b"passwd";
            let val_end = scan_kv_value(bytes, val_start, allow_hash);
            if val_end == val_start {
                return None;
            }
            return Some((val_start, val_start, val_end, val_end));
        }
    }
    None
}

/// Attempts to scan a quoted value at `pos`, avoiding false matches when a quote
/// immediately closes an enclosing outer JSON/log string (e.g. `{"u":"?token=","a":1}`).
fn try_scan_value_quoted(bytes: &[u8], pos: usize) -> Option<(usize, usize, usize)> {
    if pos >= bytes.len() {
        return None;
    }
    let first = bytes[pos];
    if first == b'"' || first == b'\'' {
        // If the byte right after this quote is a structural close/separator,
        // this quote is closing an outer string rather than opening a value.
        if let Some(&next) = bytes.get(pos + 1) {
            if matches!(next, b',' | b'}' | b']' | b')' | b'\r' | b'\n') {
                return None;
            }
        } else {
            return None;
        }
    }
    scan_quoted(bytes, pos)
}

fn is_kv_delimiter(b: u8, allow_hash: bool) -> bool {
    b.is_ascii_whitespace()
        || (!allow_hash && b == b'#')
        || matches!(
            b,
            b'&' | b';' | b',' | b'"' | b'\'' | b')' | b']' | b'}' | b'>'
        )
}

fn scan_kv_value(bytes: &[u8], start: usize, allow_hash: bool) -> usize {
    if bytes[start..].starts_with(REDACTED.as_bytes()) {
        return start + REDACTED.len();
    }
    let mut p = start;
    while p < bytes.len() && !is_kv_delimiter(bytes[p], allow_hash) {
        p += 1;
    }
    p
}

fn is_header_token_delimiter(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(b, b',' | b';' | b'"' | b'\'' | b')' | b']' | b'}' | b'>')
}

fn scan_header_token(bytes: &[u8], start: usize) -> usize {
    if bytes[start..].starts_with(REDACTED.as_bytes()) {
        return start + REDACTED.len();
    }
    let mut p = start;
    while p < bytes.len() && !is_header_token_delimiter(bytes[p]) {
        p += 1;
    }
    p
}

fn scan_until_eol_or_brace(bytes: &[u8], start: usize) -> usize {
    let mut p = start;
    while p < bytes.len() && !matches!(bytes[p], b'\r' | b'\n' | b'}' | b']') {
        p += 1;
    }
    while p > start && is_hws(bytes[p - 1]) {
        p -= 1;
    }
    p
}

fn is_cookie_list_terminator(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(b, b',' | b'"' | b'\'' | b')' | b']' | b'}' | b'>')
}

/// Scans a semicolon-delimited cookie value list such as
/// `btst_f_sessionstr=abc; btst_uuid=def; HttpOnly`.
fn scan_cookie_list(bytes: &[u8], start: usize) -> usize {
    let mut p = start;
    loop {
        if bytes[p..].starts_with(REDACTED.as_bytes()) {
            p += REDACTED.len();
        } else {
            let item_start = p;
            while p < bytes.len() && bytes[p] != b';' && !is_cookie_list_terminator(bytes[p]) {
                p += 1;
            }
            if p == item_start {
                break;
            }
        }

        if bytes.get(p) == Some(&b';') {
            p += 1;
            let next = skip_hws(bytes, p);
            if next < bytes.len()
                && !is_cookie_list_terminator(bytes[next])
                && !bytes[next..].starts_with(b"--")
            {
                p = next;
                continue;
            }
            break;
        }
        break;
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_aoqi_session_cookies() {
        let raw = "btst_f_sessionstr=SESS_998877; btst_uuid=UUID_112233; aq_qq_login_sid=QQSID_445566; game=aoqi";
        let out = redact_sensitive(raw);
        assert_eq!(
            out,
            "btst_f_sessionstr=<redacted>; btst_uuid=<redacted>; aq_qq_login_sid=<redacted>; game=aoqi"
        );
    }

    #[test]
    fn redacts_cli_cookie_flag_and_cookie_kv_and_header() {
        assert_eq!(
            redact_sensitive("engine.exe --cookie btst_f_sessionstr=abc;btst_uuid=def --fps 60"),
            "engine.exe --cookie <redacted> --fps 60"
        );
        assert_eq!(
            redact_sensitive("engine.exe --cookie \"a=1; b=2\" --headless"),
            "engine.exe --cookie \"<redacted>\" --headless"
        );
        assert_eq!(
            redact_sensitive("engine.exe --cookie=a=1;b=2 --headless"),
            "engine.exe --cookie=<redacted> --headless"
        );
        assert_eq!(
            redact_sensitive("https://aola.100bt.com/login?cookie=secret_ck&uid=42"),
            "https://aola.100bt.com/login?cookie=<redacted>&uid=42"
        );
        assert_eq!(
            redact_sensitive("Cookie: btst_f_sessionstr=abc; btst_uuid=def\r\nHost: 100bt.com"),
            "Cookie: <redacted>\r\nHost: 100bt.com"
        );
        assert_eq!(
            redact_sensitive("Set-Cookie: sid=xyz123; Path=/; HttpOnly\nContent-Type: text/html"),
            "Set-Cookie: <redacted>\nContent-Type: text/html"
        );
    }

    #[test]
    fn redacts_tokens_json_authorization_and_passwords() {
        assert_eq!(
            redact_sensitive("ws://127.0.0.1:9000/?token=ipc_secret_99&role=ui"),
            "ws://127.0.0.1:9000/?token=<redacted>&role=ui"
        );
        assert_eq!(
            redact_sensitive(r#"{"envelope":"hello","token":"ipc_secret_99","client_role":"ui"}"#),
            r#"{"envelope":"hello","token":"<redacted>","client_role":"ui"}"#
        );
        assert_eq!(
            redact_sensitive("Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig\r\nHost: api"),
            "Authorization: Bearer <redacted>\r\nHost: api"
        );
        assert_eq!(
            redact_sensitive("Authorization: Basic dXNlcjpwYXNz status=401"),
            "Authorization: Basic <redacted> status=401"
        );
        assert_eq!(
            redact_sensitive("Authorization: raw_secret_key_123"),
            "Authorization: <redacted>"
        );
        assert_eq!(
            redact_sensitive("login user=aoqi password=superSecret!123&remember=1"),
            "login user=aoqi password=<redacted>&remember=1"
        );
        assert_eq!(
            redact_sensitive(r#"Hello { token: "my_ipc_token", client_role: "ui" }"#),
            r#"Hello { token: "<redacted>", client_role: "ui" }"#
        );
    }

    #[test]
    fn redaction_is_utf8_safe_idempotent_and_preserves_benign_text() {
        let samples = [
            "奥奇传说引擎启动成功，当前FPS=60，cookie_count=3，token_limit=10",
            "登录状态: 昵称=测试员 token=中文秘钥123 password=密码!@# ok",
            "Invalid token: expected 32 hex chars",
            r#"{"url":"https://100bt.com/?token=","next":"ok"}"#,
            r#"\"token\":\"escaped_secret_42\""#,
            "Cookie: a=1; b=2",
            "Authorization: Bearer jwt.tok.sig",
            "btst_f_sessionstr=abc; btst_uuid=def; aq_qq_login_sid=ghi",
            "engine --cookie secret_val --fps 30",
        ];

        assert_eq!(redact_sensitive(samples[0]), samples[0]);
        assert_eq!(
            redact_sensitive(samples[1]),
            "登录状态: 昵称=测试员 token=<redacted> password=<redacted> ok"
        );
        assert_eq!(redact_sensitive(samples[2]), samples[2]);
        assert_eq!(redact_sensitive(samples[3]), samples[3]);
        assert_eq!(redact_sensitive(samples[4]), r#"\"token\":\"<redacted>\""#);

        for sample in samples {
            let once = redact_sensitive(sample);
            let twice = redact_sensitive(&once);
            assert_eq!(once, twice, "redaction must be idempotent for: {sample}");
        }
    }

    #[test]
    fn redacts_case_insensitive_prefixed_keys_url_fragments_and_digest_headers() {
        assert_eq!(
            redact_sensitive("https://100bt.com/?access_token=tok_abc==#login"),
            "https://100bt.com/?access_token=<redacted>#login"
        );
        assert_eq!(
            redact_sensitive("BTST_F_SESSIONSTR=S1; COOKIE=C1; PASSWORD=P#1! ok"),
            "BTST_F_SESSIONSTR=<redacted>; COOKIE=<redacted>; PASSWORD=<redacted> ok"
        );
        assert_eq!(
            redact_sensitive(
                "Authorization: Digest username=\"u\", response=\"deadbeef\"\r\nHost: 100bt.com"
            ),
            "Authorization: Digest <redacted>\r\nHost: 100bt.com"
        );
        assert_eq!(
            redact_sensitive(r#"{"access_token": "tok_123", "password": "a\"b\\c"}"#),
            r#"{"access_token": "<redacted>", "password": "<redacted>"}"#
        );
    }
}
