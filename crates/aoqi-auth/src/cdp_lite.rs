//! Lightweight loopback-only Chrome DevTools Protocol client for ephemeral cookie capture.
//!
//! Connects exclusively to `127.0.0.1` / `localhost` / `[::1]` to query
//! `/json/list` and invoke `Network.getAllCookies` (with `Storage.getCookies`
//! fallback) over RFC 6455 WebSockets. Never logs or embeds cookie values in errors.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv6Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aoqi_protocol::LoginSessionCookie;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde::Deserialize;

use crate::cookie_jar::scrub_bytes;

const CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);
const IO_TIMEOUT: Duration = Duration::from_millis(2500);
const MAX_HTTP_HEADER_SIZE: usize = 64 * 1024;
const MAX_HTTP_BODY_SIZE: usize = 4 * 1024 * 1024;
const MAX_HTTP_RAW_SIZE: usize = MAX_HTTP_BODY_SIZE + MAX_HTTP_HEADER_SIZE + 64 * 1024;
const MAX_WS_MESSAGE_SIZE: usize = 16 * 1024 * 1024;
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

const OP_CONTINUATION: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xA;

/// Target entry returned by Chromium's `GET /json/list`.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct CdpPageTarget {
    #[serde(default, rename = "type")]
    pub target_type: String,
    #[serde(default)]
    pub url: String,
    #[serde(default, rename = "webSocketDebuggerUrl")]
    pub ws_url: String,
}

#[derive(Deserialize)]
struct CdpRpcResponse {
    #[serde(default)]
    id: Option<u64>,
    #[serde(default)]
    result: Option<CdpCookiesResult>,
    #[serde(default)]
    error: Option<CdpRpcError>,
}

#[derive(Deserialize)]
struct CdpRpcError {
    #[serde(default)]
    code: i64,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct CdpCookiesResult {
    #[serde(default)]
    cookies: Vec<CdpCookie>,
}

#[derive(Deserialize)]
struct CdpCookie {
    name: String,
    value: String,
    domain: String,
    #[serde(default = "default_path")]
    path: String,
}

fn default_path() -> String {
    "/".to_owned()
}

/// Fetches all `type == "page"` targets with a debugger WebSocket URL from `127.0.0.1:<port>/json/list`.
pub(crate) fn fetch_page_targets(port: u16) -> io::Result<Vec<CdpPageTarget>> {
    let body = fetch_json_list(port)?;
    let all: Vec<CdpPageTarget> = serde_json::from_slice(&body)
        .map_err(|_| invalid_data("/json/list response is not a valid target list"))?;
    Ok(all
        .into_iter()
        .filter(|t| t.target_type == "page" && !t.ws_url.is_empty())
        .collect())
}

/// Connects to `ws_url` and retrieves all browser cookies via CDP
/// `Network.getAllCookies`, falling back to `Storage.getCookies`.
pub(crate) fn fetch_all_cookies(ws_url: &str) -> io::Result<Vec<LoginSessionCookie>> {
    let mut client = CdpWsClient::connect(ws_url)?;
    let res = match client.call_cookies("Network.getAllCookies") {
        Ok(cookies) => Ok(cookies),
        Err(_) => client.call_cookies("Storage.getCookies"),
    };
    let _ = client.close();
    res
}

struct CdpWsClient {
    reader: BufReader<TcpStream>,
    next_id: u64,
    closed: bool,
}

impl CdpWsClient {
    fn connect(ws_url: &str) -> io::Result<Self> {
        let target = LoopbackWsUrl::parse(ws_url)?;
        let addr = target.socket_addr()?;
        let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(IO_TIMEOUT))?;
        stream.set_write_timeout(Some(IO_TIMEOUT))?;
        let mut reader = BufReader::new(stream);
        ws_handshake(&mut reader, &target)?;
        Ok(Self {
            reader,
            next_id: 1,
            closed: false,
        })
    }

    fn call_cookies(&mut self, method: &str) -> io::Result<Vec<LoginSessionCookie>> {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let request = format!("{{\"id\":{id},\"method\":\"{method}\",\"params\":{{}}}}");
        self.send_frame(OP_TEXT, request.as_bytes())?;

        loop {
            let mut payload = self.read_text_message_bytes()?;
            let parsed = serde_json::from_slice::<CdpRpcResponse>(&payload);
            scrub_bytes(&mut payload);

            let response = match parsed {
                Ok(resp) => resp,
                Err(_) => {
                    self.closed = true;
                    return Err(invalid_data("CDP response was not valid JSON"));
                }
            };

            if response.id != Some(id) {
                continue;
            }
            if let Some(err) = response.error {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    format!("CDP {method} failed [{}]: {}", err.code, err.message),
                ));
            }
            let result = response
                .result
                .ok_or_else(|| invalid_data("CDP response missing result"))?;

            return Ok(result
                .cookies
                .into_iter()
                .map(|c| LoginSessionCookie {
                    name: c.name,
                    value: c.value,
                    domain: c.domain,
                    path: if c.path.is_empty() {
                        "/".to_owned()
                    } else {
                        c.path
                    },
                })
                .collect());
        }
    }

    fn close(&mut self) -> io::Result<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.send_frame(OP_CLOSE, &1000u16.to_be_bytes())
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> io::Result<()> {
        let frame = encode_client_frame(opcode, payload);
        let stream = self.reader.get_mut();
        stream.write_all(&frame).map_err(map_timeout)?;
        stream.flush().map_err(map_timeout)
    }

    fn read_text_message_bytes(&mut self) -> io::Result<Vec<u8>> {
        if self.closed {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "WebSocket is closed",
            ));
        }
        let mut fragmented: Option<(u8, Vec<u8>)> = None;
        loop {
            let frame = match read_frame(&mut self.reader).map_err(map_timeout) {
                Ok(frame) => frame,
                Err(err) => {
                    self.closed = true;
                    return Err(err);
                }
            };
            match frame.opcode {
                OP_PING => {
                    if let Err(err) = self.send_frame(OP_PONG, &frame.payload) {
                        self.closed = true;
                        return Err(err);
                    }
                }
                OP_PONG => {}
                OP_CLOSE => {
                    let _ = self.send_frame(OP_CLOSE, &frame.payload);
                    self.closed = true;
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "WebSocket closed by peer",
                    ));
                }
                OP_TEXT | OP_BINARY => {
                    if fragmented.is_some() {
                        self.closed = true;
                        return Err(invalid_data("overlapping fragmented WebSocket frames"));
                    }
                    if frame.fin {
                        if frame.opcode == OP_TEXT {
                            return Ok(frame.payload);
                        }
                    } else {
                        fragmented = Some((frame.opcode, frame.payload));
                    }
                }
                OP_CONTINUATION => {
                    let finished = match fragmented.as_mut() {
                        Some((opcode, buffer)) => {
                            if buffer.len().saturating_add(frame.payload.len())
                                > MAX_WS_MESSAGE_SIZE
                            {
                                self.closed = true;
                                return Err(invalid_data("WebSocket message exceeded size limit"));
                            }
                            buffer.extend_from_slice(&frame.payload);
                            if frame.fin {
                                Some(*opcode == OP_TEXT)
                            } else {
                                None
                            }
                        }
                        None => {
                            self.closed = true;
                            return Err(invalid_data("unexpected continuation frame"));
                        }
                    };
                    if let Some(is_text) = finished {
                        if let Some((_, payload)) = fragmented.take() {
                            if is_text {
                                return Ok(payload);
                            }
                        }
                    }
                }
                _ => {
                    self.closed = true;
                    return Err(invalid_data("unsupported WebSocket opcode"));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Loopback HTTP `/json/list`
// ---------------------------------------------------------------------------

fn fetch_json_list(port: u16) -> io::Result<Vec<u8>> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;

    let request = format!(
        "GET /json/list HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).map_err(map_timeout)?;
    stream.flush().map_err(map_timeout)?;

    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if raw.len().saturating_add(n) > MAX_HTTP_RAW_SIZE {
                    return Err(invalid_data("/json/list response too large"));
                }
                raw.extend_from_slice(&buf[..n]);
                if http_response_is_complete(&raw)? {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(map_timeout(err)),
        }
    }
    parse_http_response(&raw)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn http_response_is_complete(raw: &[u8]) -> io::Result<bool> {
    let (header_end, sep_len) = if let Some(idx) = find_subslice(raw, b"\r\n\r\n") {
        (idx, 4)
    } else if let Some(idx) = find_subslice(raw, b"\n\n") {
        (idx, 2)
    } else {
        return Ok(false);
    };

    let head = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| invalid_data("HTTP headers are not UTF-8"))?;
    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in head.lines().skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            content_length = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| invalid_data("invalid Content-Length"))?,
            );
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && value
                .split(',')
                .any(|c| c.trim().eq_ignore_ascii_case("chunked"))
        {
            chunked = true;
        }
    }

    let body = &raw[header_end + sep_len..];
    if chunked {
        return chunked_body_complete(body);
    }
    if let Some(len) = content_length {
        if len > MAX_HTTP_BODY_SIZE {
            return Err(invalid_data("HTTP body exceeds size limit"));
        }
        return Ok(body.len() >= len);
    }
    Ok(false)
}

fn chunked_body_complete(mut data: &[u8]) -> io::Result<bool> {
    loop {
        let Some(line_end) = find_subslice(data, b"\r\n") else {
            return Ok(false);
        };
        let line = std::str::from_utf8(&data[..line_end])
            .map_err(|_| invalid_data("chunk-size line is not UTF-8"))?;
        let size_text = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| invalid_data("invalid chunk size"))?;
        data = &data[line_end + 2..];
        if size == 0 {
            if data.starts_with(b"\r\n") {
                return Ok(true);
            }
            return Ok(data.len() >= 4 && find_subslice(data, b"\r\n\r\n").is_some());
        }
        if size > data.len() || data.len() - size < 2 {
            return Ok(false);
        }
        if &data[size..size + 2] != b"\r\n" {
            return Err(invalid_data("missing CRLF after chunk"));
        }
        data = &data[size + 2..];
    }
}

fn parse_http_response(raw: &[u8]) -> io::Result<Vec<u8>> {
    let (header_end, sep_len) = if let Some(idx) = find_subslice(raw, b"\r\n\r\n") {
        (idx, 4)
    } else if let Some(idx) = find_subslice(raw, b"\n\n") {
        (idx, 2)
    } else {
        return Err(invalid_data("HTTP response missing header terminator"));
    };

    let head = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| invalid_data("HTTP headers are not UTF-8"))?;
    let body = &raw[header_end + sep_len..];
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or("").trim();
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    let status_code = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") || status_code != "200" {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("DevTools HTTP endpoint returned non-200 status: {status_code}"),
        ));
    }

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            content_length = Some(
                value
                    .parse::<usize>()
                    .map_err(|_| invalid_data("invalid Content-Length"))?,
            );
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            && value
                .split(',')
                .any(|c| c.trim().eq_ignore_ascii_case("chunked"))
        {
            chunked = true;
        }
    }

    if chunked {
        return decode_chunked(body);
    }
    if let Some(len) = content_length {
        if len > MAX_HTTP_BODY_SIZE {
            return Err(invalid_data("HTTP body exceeds size limit"));
        }
        if body.len() < len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "HTTP body truncated",
            ));
        }
        return Ok(body[..len].to_vec());
    }
    if body.len() > MAX_HTTP_BODY_SIZE {
        return Err(invalid_data("HTTP body exceeds size limit"));
    }
    Ok(body.to_vec())
}

fn decode_chunked(mut data: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = find_subslice(data, b"\r\n")
            .ok_or_else(|| invalid_data("chunked body missing CRLF"))?;
        let line = std::str::from_utf8(&data[..line_end])
            .map_err(|_| invalid_data("chunk-size line is not UTF-8"))?;
        let size_text = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| invalid_data("invalid chunk size"))?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if out.len().saturating_add(size) > MAX_HTTP_BODY_SIZE {
            return Err(invalid_data("chunked HTTP body exceeds size limit"));
        }
        if size > data.len() || data.len() - size < 2 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "chunked HTTP body truncated",
            ));
        }
        out.extend_from_slice(&data[..size]);
        if &data[size..size + 2] != b"\r\n" {
            return Err(invalid_data("missing CRLF after chunk data"));
        }
        data = &data[size + 2..];
    }
}

// ---------------------------------------------------------------------------
// Loopback WebSocket URL, Handshake, and RFC 6455 Framing
// ---------------------------------------------------------------------------

struct LoopbackWsUrl {
    host: String,
    port: u16,
    path: String,
    host_header: String,
}

impl LoopbackWsUrl {
    fn parse(url: &str) -> io::Result<Self> {
        let rest = url
            .strip_prefix("ws://")
            .ok_or_else(|| invalid_input("only ws:// loopback URLs are supported"))?;
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        if authority.is_empty() || path.bytes().any(|b| b <= 0x20 || b >= 0x7f || b == b'#') {
            return Err(invalid_input("invalid WebSocket URL"));
        }

        let (host, port_text) = if let Some(stripped) = authority.strip_prefix('[') {
            let end = stripped
                .find(']')
                .ok_or_else(|| invalid_input("unterminated IPv6 host"))?;
            let host = format!("[{}]", &stripped[..end]);
            let after = &stripped[end + 1..];
            let port = if after.is_empty() {
                None
            } else {
                Some(
                    after
                        .strip_prefix(':')
                        .ok_or_else(|| invalid_input("invalid IPv6 port separator"))?,
                )
            };
            (host, port)
        } else {
            let mut parts = authority.split(':');
            let host = parts.next().unwrap_or("");
            let port = parts.next();
            if parts.next().is_some() {
                return Err(invalid_input("invalid host:port"));
            }
            (host.to_owned(), port)
        };

        if !matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]") {
            return Err(invalid_input("WebSocket target must be a loopback address"));
        }

        let port = match port_text {
            None => 80u16,
            Some(text) => {
                let port: u16 = text
                    .parse()
                    .map_err(|_| invalid_input("invalid WebSocket port"))?;
                if port == 0 {
                    return Err(invalid_input("WebSocket port must be non-zero"));
                }
                port
            }
        };

        let host_header = format!("{host}:{port}");
        Ok(Self {
            host,
            port,
            path: path.to_owned(),
            host_header,
        })
    }

    fn socket_addr(&self) -> io::Result<SocketAddr> {
        match self.host.as_str() {
            "127.0.0.1" | "localhost" => Ok(SocketAddr::from(([127, 0, 0, 1], self.port))),
            "[::1]" => Ok(SocketAddr::from((Ipv6Addr::LOCALHOST, self.port))),
            _ => Err(invalid_input("non-loopback WebSocket host")),
        }
    }
}

fn ws_handshake(reader: &mut BufReader<TcpStream>, target: &LoopbackWsUrl) -> io::Result<()> {
    let mut nonce = [0u8; 16];
    fill_pseudorandom(&mut nonce);
    let key = BASE64_STANDARD.encode(nonce);

    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
        target.path, target.host_header, key
    );
    let stream = reader.get_mut();
    stream.write_all(request.as_bytes()).map_err(map_timeout)?;
    stream.flush().map_err(map_timeout)?;

    let head_bytes = read_http_header_block(reader, MAX_HTTP_HEADER_SIZE)?;
    let head = std::str::from_utf8(&head_bytes)
        .map_err(|_| invalid_data("WebSocket handshake headers are not UTF-8"))?;

    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or("").trim();
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    let status = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") || status != "101" {
        return Err(invalid_data("WebSocket handshake did not return HTTP 101"));
    }

    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("sec-websocket-accept") {
            let expected = websocket_accept(&key);
            if value.trim() != expected {
                return Err(invalid_data("WebSocket Sec-WebSocket-Accept mismatch"));
            }
        }
    }
    Ok(())
}

fn read_http_header_block<R: BufRead>(reader: &mut R, limit: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let mut line = Vec::new();
        let n = reader.read_until(b'\n', &mut line).map_err(map_timeout)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF while reading WebSocket handshake",
            ));
        }
        if out.len().saturating_add(line.len()) > limit {
            return Err(invalid_data("WebSocket handshake headers too large"));
        }
        let is_end = line == b"\r\n" || line == b"\n";
        out.extend_from_slice(&line);
        if is_end {
            return Ok(out);
        }
    }
}

pub(crate) fn websocket_accept(key: &str) -> String {
    let mut input = Vec::with_capacity(key.trim().len() + WS_GUID.len());
    input.extend_from_slice(key.trim().as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    BASE64_STANDARD.encode(sha1(&input))
}

struct Frame {
    fin: bool,
    opcode: u8,
    payload: Vec<u8>,
}

fn encode_client_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut mask = [0u8; 4];
    fill_pseudorandom(&mut mask);
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | (opcode & 0x0f));
    let len = payload.len();
    if len <= 125 {
        out.push(0x80 | len as u8);
    } else if len <= 0xffff {
        out.push(0x80 | 126);
        out.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        out.push(0x80 | 127);
        out.extend_from_slice(&(len as u64).to_be_bytes());
    }
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i & 3]));
    out
}

fn read_frame<R: Read>(reader: &mut R) -> io::Result<Frame> {
    let mut header = [0u8; 2];
    reader.read_exact(&mut header)?;
    let fin = header[0] & 0x80 != 0;
    let rsv = header[0] & 0x70;
    let opcode = header[0] & 0x0f;
    let masked = header[1] & 0x80 != 0;
    let len7 = header[1] & 0x7f;

    if rsv != 0 {
        return Err(invalid_data("WebSocket reserved bits set"));
    }
    let length = match len7 {
        0..=125 => len7 as u64,
        126 => {
            let mut ext = [0u8; 2];
            reader.read_exact(&mut ext)?;
            u16::from_be_bytes(ext) as u64
        }
        127 => {
            let mut ext = [0u8; 8];
            reader.read_exact(&mut ext)?;
            u64::from_be_bytes(ext)
        }
        _ => unreachable!(),
    };
    let length = usize::try_from(length)
        .map_err(|_| invalid_data("WebSocket payload length overflow"))?;
    if length > MAX_WS_MESSAGE_SIZE {
        return Err(invalid_data("WebSocket payload exceeds size limit"));
    }

    let mask = if masked {
        let mut key = [0u8; 4];
        reader.read_exact(&mut key)?;
        Some(key)
    } else {
        None
    };

    let mut payload = vec![0u8; length];
    if length > 0 {
        reader.read_exact(&mut payload)?;
    }
    if let Some(key) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= key[i & 3];
        }
    }
    Ok(Frame {
        fin,
        opcode,
        payload,
    })
}

fn fill_pseudorandom(out: &mut [u8]) {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut state = (nanos as u64) ^ ((nanos >> 64) as u64).rotate_left(17);
    let count = COUNTER.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
    state ^= (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    state ^= count.rotate_left(23);
    for chunk in out.chunks_mut(8) {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        let bytes = z.to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
}

/// Standard SHA-1 solely for RFC 6455 `Sec-WebSocket-Accept` handshake validation.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let o = i * 4;
            *word = u32::from_be_bytes([chunk[o], chunk[o + 1], chunk[o + 2], chunk[o + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut digest = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        digest[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

fn invalid_input(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

fn invalid_data(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn map_timeout(err: io::Error) -> io::Error {
    if err.kind() == io::ErrorKind::WouldBlock {
        io::Error::new(io::ErrorKind::TimedOut, "socket I/O timed out")
    } else {
        err
    }
}
